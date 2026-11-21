use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::yield_now;
use embassy_net::{iface::Iface, tcp::TcpSocket, wire::SocketAddr};
use embassy_time::{Duration, with_timeout};
use embedded_io_async::{Read, Write};
use esp32_led_mqtt::ota_http::{self, Request};
use heapless::String;
use log::warn;
use mbedtls_rs::TlsGroup;

use super::{EspUpload, UPLOAD, refusal, rollback_enabled, status};
use crate::flash::{self, Job};

static AVAILABLE: AtomicBool = AtomicBool::new(false);
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const UPDATE_SECONDS: u64 = if cfg!(feature = "thread") { 1200 } else { 180 };
const UPDATE_TIMEOUT: Duration = Duration::from_secs(UPDATE_SECONDS);
pub const DOWNLOAD_WATCHDOG_SECONDS: u64 = UPDATE_SECONDS + 10;
/// Only P-256 reaches the ECC accelerator, and it must be offered alone: with X25519
/// also listed, Google's servers pick X25519 even when P-256 comes first. TLS 1.3
/// requires servers to support P-256, so there is no fallback.
const KEY_EXCHANGE_GROUPS: &[TlsGroup] = &[TlsGroup::Secp256r1];

/// Network and TLS context for downloading updates.
pub struct Client {
    iface: Iface<'static>,
    tls: &'static mbedtls_rs::Tls<'static>,
}

/// Starts the update, or reports why it won't both on the status and to the caller.
pub fn submit(payload: &[u8], retained: bool) -> Result<(), &'static str> {
    let result = (|| {
        if retained {
            return Err("retained_command");
        }
        if !AVAILABLE.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        let request = Request::parse(payload, option_env!("OTA_ALLOW_HTTP") == Some("1"))
            .map_err(|_| "invalid_command")?;
        if !flash::try_claim() {
            return Err("busy");
        }
        flash::queue(Job::Ota(request));
        Ok(())
    })();
    if let Err(reason) = result {
        status("rejected", reason, 0);
    }
    result
}

/// Whether this image was built with the settings required to download updates.
pub fn pull_enabled() -> bool {
    rollback_enabled()
}

/// Enables downloads when configured. Call only after `confirm_boot` succeeds.
pub fn client(iface: Option<Iface<'static>>, tls_context: crate::tls::Context) -> Option<Client> {
    let (client, disabled_reason) = if pull_enabled() {
        match (iface, tls_context) {
            (Some(iface), Ok(tls)) => (Some(Client { iface, tls }), ""),
            (Some(_), Err(reason)) => (None, reason),
            (None, _) => (None, "configure_network_and_ota"),
        }
    } else {
        (None, "configure_network_and_ota")
    };
    AVAILABLE.store(client.is_some(), Ordering::Release);
    if client.is_some() {
        status("ready", "", 0);
    } else {
        status("disabled", disabled_reason, 0);
    }
    client
}

/// Returns whether mai-ota activated the image and scheduled the reboot.
pub async fn update(client: &Client, request: &Request) -> bool {
    status("downloading", "", 0);
    let mut guard = UPLOAD.lock().await;
    let Some(upload) = guard.as_mut() else {
        status("failed", "unavailable", 0);
        return false;
    };
    match with_timeout(
        UPDATE_TIMEOUT,
        download(client.tls, client.iface, upload, request),
    )
    .await
    .unwrap_or(Err("timeout"))
    {
        Ok(()) => {
            AVAILABLE.store(false, Ordering::Release);
            status("rebooting", "verified", 100);
            true
        }
        Err(reason) => {
            upload.abort();
            warn!("OTA failed: {}", reason);
            status("failed", reason, 0);
            false
        }
    }
}

async fn download(
    tls_context: &mbedtls_rs::Tls<'static>,
    iface: Iface<'static>,
    ota: &mut EspUpload,
    request: &Request,
) -> Result<(), &'static str> {
    let address = crate::resolve(iface, &request.host).await?;
    let mut rx = [0; 4096];
    let mut tx = [0; 2048];
    let mut socket = TcpSocket::new(iface.stack(), &mut rx, &mut tx).map_err(|_| "socket")?;
    socket.set_timeout(Some(READ_TIMEOUT));
    with_timeout(
        READ_TIMEOUT,
        socket.connect(SocketAddr::new(address, request.port)),
    )
    .await
    .map_err(|_| "connect_timeout")?
    .map_err(|_| "connect")?;
    if request.tls {
        let mut stream = crate::tls::connect(
            tls_context,
            crate::tls::Socket(socket),
            &request.host,
            KEY_EXCHANGE_GROUPS,
        )
        .await?;
        transfer(&mut stream, ota, request).await
    } else {
        transfer(&mut socket, ota, request).await
    }
}

async fn transfer<IO: Read + Write>(
    io: &mut IO,
    ota: &mut EspUpload,
    request: &Request,
) -> Result<(), &'static str> {
    let (open, close) = if request.host.contains(':') {
        ("[", "]")
    } else {
        ("", "")
    };
    let get: String<768> = heapless::format!(
        "GET {} HTTP/1.1\r\nHost: {open}{}{close}:{}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        request.path,
        request.host,
        request.port
    )
    .map_err(|_| "url")?;
    with_timeout(READ_TIMEOUT, io.write_all(get.as_bytes()))
        .await
        .map_err(|_| "request_timeout")?
        .map_err(|_| "request")?;
    with_timeout(READ_TIMEOUT, io.flush())
        .await
        .map_err(|_| "request_timeout")?
        .map_err(|_| "request")?;
    let mut headers = [0; 2048];
    let mut len = 0;
    loop {
        if len == headers.len() {
            return Err("headers_too_large");
        }
        read_exact(io, &mut headers[len..len + 1]).await?;
        len += 1;
        if headers[..len].ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let size = ota_http::content_length(&headers[..len]).map_err(|_| "http_framing")?;
    ota.begin(Some(u64::from(size))).map_err(refusal)?;
    let mut offset = 0;
    let mut block = [0; 1024];
    let mut last_percent = 0;
    while offset < size as usize {
        let count = (size as usize - offset).min(block.len());
        read_exact(io, &mut block[..count]).await?;
        ota.write(offset, &block[..count]).await.map_err(refusal)?;
        offset += count;
        let percent = (offset * 100 / size as usize) as u8;
        if percent / 10 != last_percent / 10 {
            status("downloading", "", percent);
            last_percent = percent;
        }
        yield_now().await;
    }
    ota.commit().await.map_err(refusal)
}

async fn read_exact<IO: Read>(io: &mut IO, mut buffer: &mut [u8]) -> Result<(), &'static str> {
    while !buffer.is_empty() {
        let count = with_timeout(READ_TIMEOUT, io.read(buffer))
            .await
            .map_err(|_| "read_timeout")?
            .map_err(|_| "read")?;
        if count == 0 {
            return Err("truncated");
        }
        buffer = &mut buffer[count..];
    }
    Ok(())
}
