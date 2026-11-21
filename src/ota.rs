//! Application policy and status for the shared mai-ota updater.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_net::iface::Iface;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, watch::Watch};
use embassy_time::{Duration, Timer};
use heapless::String;
use mai_ota::{Event, Ota, Slot, Upload};

use crate::flash::SharedFlash;

#[cfg(feature = "_control")]
mod download;
#[cfg(feature = "_control")]
pub use download::{DOWNLOAD_WATCHDOG_SECONDS, client, pull_enabled, submit, update};
#[cfg(feature = "_control")]
pub use esp32_led_mqtt::ota_http::Request;

#[cfg(feature = "_control")]
pub type DownloadContext = crate::tls::Context;
#[cfg(not(feature = "_control"))]
pub type DownloadContext = ();

pub const PROJECT: &str = env!("FIRMWARE_APP_PROJECT");
pub const VERSION: &str = env!("FIRMWARE_BUILD_ID");

pub static LED_READY: AtomicBool = AtomicBool::new(false);
pub static MQTT_READY: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "coap")]
pub static COAP_AUTHENTICATED: AtomicBool = AtomicBool::new(false);

pub static STATUS: Watch<CriticalSectionRawMutex, String<192>, 2> = Watch::new();

pub type EspSlot = mai_ota::esp::Slot<CriticalSectionRawMutex>;
#[cfg(feature = "_control")]
type EspUpload = Upload<EspSlot>;
#[cfg(feature = "_control")]
static UPLOAD: embassy_sync::mutex::Mutex<CriticalSectionRawMutex, Option<EspUpload>> =
    embassy_sync::mutex::Mutex::new(None);

pub fn status(state: &str, detail: &str, percent: u8) {
    crate::memory::report(state);
    let value = heapless::format!(
        "{{\"state\":\"{}\",\"detail\":\"{}\",\"progress\":{},\"running_build\":\"{}\"}}",
        state,
        detail,
        percent,
        VERSION,
    )
    .expect("bounded OTA status");
    STATUS.sender().send(value);
}

pub fn events(event: Event) {
    match event {
        Event::Trial => status("trial", "health_check", 0),
        Event::RolledBack => status("rolled_back", "", 0),
        _ => {}
    }
}

#[cfg(feature = "_control")]
pub fn rollback_enabled() -> bool {
    option_env!("OTA_ROLLBACK_BOOTLOADER") == Some("1")
}

pub async fn init(flash: &'static SharedFlash) -> Option<Ota<EspSlot>> {
    let mut ota = mai_ota::esp::ota_with(PROJECT, VERSION, flash, events, image_policy).await?;
    ota.boot.trial_timeout = Duration::from_secs(120);
    Some(ota)
}

pub async fn run<S: Slot>(
    ota: Ota<S>,
    install: impl AsyncFnOnce(Upload<S>),
    serve: impl Future<Output = ()>,
) {
    let confirm = ota.slot.confirm();
    install(Upload::new(ota.slot, ota.board, ota.events)).await;
    embassy_futures::join::join(mai_ota::supervise(ota.boot, confirm, ota.events), serve).await;
}

pub async fn install(upload: Upload<EspSlot>) {
    #[cfg(feature = "_control")]
    if rollback_enabled() {
        *UPLOAD.lock().await = Some(upload);
    }
    #[cfg(not(feature = "_control"))]
    let _ = upload;
}

fn image_policy(
    image: &mai_ota::image::EspDescriptor<'_>,
    board: &str,
    running: &str,
) -> Result<(), &'static str> {
    #[cfg(feature = "_control")]
    let alternate = crate::config::alternate_profile_saved()
        && image.project == env!("FIRMWARE_ALTERNATE_PROJECT").as_bytes();
    #[cfg(not(feature = "_control"))]
    let alternate = false;
    if image.project != board.as_bytes() && !alternate {
        return Err("wrong_project");
    }
    if image.version == running.as_bytes() {
        return Err("already_running");
    }
    Ok(())
}

pub async fn prove_health(iface: Option<Iface<'static>>, control_required: bool) {
    while mai_ota::on_trial() {
        #[cfg(feature = "coap")]
        let coap = COAP_AUTHENTICATED.load(Ordering::Acquire);
        #[cfg(not(feature = "coap"))]
        let coap = false;
        if LED_READY.load(Ordering::Relaxed)
            && (!control_required || MQTT_READY.load(Ordering::Acquire) || coap)
            && iface.is_some_and(|iface| iface.is_config_up())
        {
            mai_ota::prove();
            break;
        }
        Timer::after_millis(100).await;
    }
    while mai_ota::on_trial() {
        Timer::after_millis(100).await;
    }
}

#[cfg(feature = "_control")]
fn refusal(failure: mai_ota::Refusal) -> &'static str {
    use mai_ota::Refusal;
    match failure {
        Refusal::OnTrial | Refusal::Unavailable => "unavailable",
        Refusal::NotBegun | Refusal::OutOfOrder | Refusal::Length => "image_length",
        Refusal::TooLarge(_) => "image_too_large",
        Refusal::Image(reason) => reason,
        Refusal::Flash => "flash",
    }
}

#[cfg(feature = "coap")]
mod coap;
#[cfg(feature = "coap")]
pub use coap::CoapUpload;
