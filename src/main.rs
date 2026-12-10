#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]

use embassy_executor::Spawner;
#[cfg(feature = "wifi")]
use embassy_net::{Runner, StackStorage, StaticPool};
#[cfg(any(feature = "wifi", feature = "_control"))]
use embassy_time::Duration;
#[cfg(feature = "wifi")]
use embassy_time::Timer;
use embassy_time::{Instant, Ticker};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    efuse,
    gpio::{Input, Output, OutputConfig},
    ram,
    rmt::{PulseCode, Rmt, RmtConfig, TxChannel, TxConfig},
    time::Rate,
    timer::timg::TimerGroup,
};
#[cfg(feature = "wifi")]
use esp_radio::wifi::{
    self, Config, ControllerConfig, Interface, PowerSaveMode, WifiController, sta::StationConfig,
};
use esp32_led_mqtt::{EffectId, EffectRuntime, corrected};
use log::{error, info, warn};
use smart_leds::RGB8;
use static_cell::StaticCell;

mod button;
#[cfg(feature = "_control")]
mod c_shims;
#[cfg(feature = "coap")]
mod coap;
mod config;
mod flash;
mod identity;
mod light_state;
#[cfg(feature = "coap")]
mod log_sink;
#[cfg(all(feature = "wifi", feature = "mdns"))]
mod mdns;
#[cfg(feature = "thread")]
mod thread;

#[cfg(any(
    all(feature = "wifi", feature = "thread"),
    not(any(feature = "wifi", feature = "thread"))
))]
compile_error!("select exactly one of the wifi and thread features");
mod memory;
#[cfg(feature = "mqtt")]
mod mqtt;
#[cfg(any(
    feature = "coap",
    feature = "mqtt",
    all(feature = "wifi", feature = "mdns")
))]
mod network;
mod ota;
#[cfg(feature = "_control")]
mod tls;
#[cfg(feature = "_control")]
mod tsens;

use identity::DeviceIdentity;
use light_state::{effect_params, get as light_state};

// LED count, timing, color order and pins come from hardware.json via build.rs.
include!(concat!(env!("OUT_DIR"), "/hardware.rs"));

/// Every packet in flight or queued in a UDP socket. A buffer holds a whole Wi-Fi frame.
#[cfg(feature = "wifi")]
static PACKET_POOL: StaticPool<1536, 16, 4> = StaticPool::new();

// Transport clients use the embedded version to identify the running build.
esp_bootloader_esp_idf::esp_app_desc!(
    env!("FIRMWARE_BUILD_ID"),
    env!("FIRMWARE_APP_PROJECT"),
    env!("FIRMWARE_BUILD_TIME"),
    env!("FIRMWARE_BUILD_DATE"),
    esp_bootloader_esp_idf::ESP_IDF_COMPATIBLE_VERSION,
    esp_bootloader_esp_idf::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    esp_bootloader_esp_idf::SECURE_VERSION
);

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static STATIC_CELL: StaticCell<$t> = StaticCell::new();
        STATIC_CELL.init($val)
    }};
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    #[cfg(feature = "coap")]
    log_sink::init();
    #[cfg(not(feature = "coap"))]
    esp_println::logger::init_logger_from_env();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    // MQTT remains connected while OTA negotiates a second TLS session.
    esp_alloc::heap_allocator!(size: 100 * 1024);

    let mut timg0 = TimerGroup::new(peripherals.TIMG0);
    // Outlasts the two-minute OTA trial window; flash::task disables it afterwards.
    flash::arm_watchdog(&mut timg0.wdt, 125);
    esp_rtos::start(timg0.timer0);

    info!(
        "Starting LED firmware {} hardware {}",
        env!("FIRMWARE_BUILD_ID"),
        env!("FIRMWARE_HARDWARE_ID")
    );
    let (usb_rx, _usb_tx) = esp_hal::usb::usb_serial_jtag::UsbSerialJtag::new(
        peripherals.USB_DEVICE,
        peripherals.GPIO13,
        peripherals.GPIO12,
        Default::default(),
    )
    .expect("failed to configure USB serial/JTAG")
    .into_async()
    .split();
    spawner.spawn(config::usb_task(usb_rx).unwrap());
    let (mut flash, layout) = flash::open(peripherals.FLASH);
    let loaded = match layout {
        Ok(()) => config::load(&mut flash::settings_storage(&mut flash)).await,
        Err(reason) => Err(reason),
    };
    let device_config = match loaded {
        Ok(Some(config)) => Some(&*mk_static!(
            esp32_led_mqtt::device_config::DeviceConfig,
            config
        )),
        Ok(None) => {
            warn!("Device configuration required; provision over USB");
            None
        }
        Err(reason) => {
            warn!("Device configuration unavailable: {}", reason);
            None
        }
    };
    // The 802.15.4 driver does not register an entropy source with esp-hal.
    // On Wi-Fi, the ADC supplies entropy before first provisioning.
    if cfg!(feature = "thread") || device_config.is_none() {
        mk_static!(
            esp_hal::rng::TrngSource<'static>,
            esp_hal::rng::TrngSource::new(peripherals.RNG, peripherals.ADC1)
        );
    }
    let identity = mk_static!(
        DeviceIdentity,
        DeviceIdentity::from_base_mac(efuse::base_mac_address())
    );
    info!("Device identity {}", identity.slug.as_str());

    let rmt = Rmt::new(
        peripherals.RMT,
        RmtConfig::default().with_frequency(Rate::from_mhz(80)),
    )
    .expect("failed to initialize RMT");
    // The extra RAM blocks give LED transmission more time between refills.
    let strip = rmt
        .tx_channel(
            (
                peripherals.RMT_CH0,
                peripherals.RMT_CH1,
                peripherals.RMT_CH2,
                peripherals.RMT_CH3,
            ),
            TxConfig::default(),
        )
        .expect("failed to configure RMT LED channel")
        .with_pin(led_data_pin!(peripherals));

    let led_power_pin: Option<esp_hal::gpio::AnyPin<'static>> = led_power_pin!(peripherals);
    let led_power = led_power_pin.map(|pin| {
        let level = if light_state().on {
            LED_POWER_ACTIVE_LEVEL
        } else {
            !LED_POWER_ACTIVE_LEVEL
        };
        Output::new(pin, level, OutputConfig::default())
    });

    // Buttons are active-low.
    let button_pin: Option<esp_hal::gpio::AnyPin<'static>> = button_pin!(peripherals);
    if let Some(pin) = button_pin {
        let button = Input::new(
            pin,
            esp_hal::gpio::InputConfig::default().with_pull(esp_hal::gpio::Pull::Up),
        );
        spawner.spawn(button::task(button).unwrap());
    }

    #[cfg(feature = "_control")]
    spawner.spawn(tsens::task(tsens::ChipTemp::new(peripherals.TSENS)).unwrap());

    let mut network = None;
    #[cfg(feature = "_control")]
    let mut download_context: ota::DownloadContext = Err("tls_disabled");
    #[cfg(not(feature = "_control"))]
    let download_context: ota::DownloadContext = ();
    let control_required = device_config.is_some_and(|settings| {
        (cfg!(feature = "mqtt") && !settings.mqtt_broker.is_empty())
            || (cfg!(feature = "coap") && settings.has_coap_keys())
    });
    if let Some(settings) = device_config {
        #[cfg(feature = "wifi")]
        let iface = start_wifi(spawner, peripherals.WIFI, settings);
        #[cfg(feature = "_control")]
        // This also starts the crypto work queues, which CoAP needs even without TLS: its
        // operations would hang without them.
        if settings.mqtt_tls || ota::pull_enabled() || cfg!(feature = "coap") {
            download_context = tls::initialize(
                mbedtls_rs::sys::hook::backend::esp::EspAccel::new()
                    .with_sha(peripherals.SHA)
                    .with_rsa(peripherals.RSA)
                    .with_aes(peripherals.AES)
                    .with_ecc(peripherals.ECC),
            );
            if let Err(reason) = download_context {
                warn!("TLS initialization failed: {}", reason);
            }
        }
        #[cfg(feature = "thread")]
        let iface = thread::start(spawner, peripherals.IEEE802154, settings, identity).await;
        if let Some(iface) = iface {
            #[cfg(any(feature = "mqtt", all(feature = "wifi", feature = "mdns")))]
            spawner.spawn(network::task(iface).unwrap());
            #[cfg(feature = "mqtt")]
            if !settings.mqtt_broker.is_empty() {
                spawner.spawn(mqtt::task(iface, identity, settings, download_context).unwrap());
            }
            #[cfg(feature = "coap")]
            if settings.has_coap_keys() {
                spawner.spawn(coap::task(iface, identity, settings).unwrap());
            }
            #[cfg(all(feature = "wifi", feature = "mdns"))]
            spawner.spawn(mdns::task(iface, identity, settings.has_coap_keys()).unwrap());
            network = Some(iface);
        }
    }
    spawner.spawn(
        flash::task(
            network,
            mk_static!(flash::SharedFlash, flash::SharedFlash::new(flash)),
            timg0.wdt,
            layout,
            download_context,
            control_required,
        )
        .unwrap(),
    );
    memory::report("boot_ready");
    run_led_loop(strip, led_power).await
}

async fn run_led_loop(
    mut strip: TxChannel<'_, esp_hal::Blocking>,
    mut led_power: Option<Output<'static>>,
) -> ! {
    let mut effect_runtime =
        EffectRuntime::<LED_COUNT>::new(effect_params(EffectId::Rainbow, light_state()));
    let mut led_power_on = light_state().on;
    let mut ticker = Ticker::every(LED_FRAME_INTERVAL);
    let mut pulses = [PulseCode::default(); LED_COUNT * 24 + 1];

    loop {
        ticker.next().await;
        let now_us = Instant::now().as_micros() as u32;
        let state = light_state();
        let light_on = state.on;
        if light_on && !led_power_on {
            if let Some(power) = led_power.as_mut() {
                power.set_level(LED_POWER_ACTIVE_LEVEL);
            }
            led_power_on = true;
        }

        let mut output = match (light_on, state.effect) {
            (false, _) => [RGB8 { r: 0, g: 0, b: 0 }; LED_COUNT],
            (true, Some(effect_id)) => {
                effect_runtime.set_effect(effect_params(effect_id, state));
                corrected(effect_runtime.render(now_us), state.brightness)
            }
            (true, None) => corrected(&[state.color; LED_COUNT], state.brightness),
        };

        if LED_REVERSED {
            output.reverse();
        }
        write_frame(&mut strip, &output, &mut pulses);
        if !light_on && led_power_on {
            if let Some(power) = led_power.as_mut() {
                power.set_level(!LED_POWER_ACTIVE_LEVEL);
            }
            led_power_on = false;
        }
    }
}

fn write_frame(
    strip: &mut TxChannel<'_, esp_hal::Blocking>,
    output: &[RGB8; LED_COUNT],
    pulses: &mut [PulseCode; LED_COUNT * 24 + 1],
) {
    use esp_hal::gpio::Level::{High, Low};

    let mhz = strip.tick_rate().as_mhz();
    let bits = LED_BIT_TIMING_NS.map(|[high, low]| {
        PulseCode::new(
            High,
            (high * mhz / 1000) as u16,
            Low,
            (low * mhz / 1000) as u16,
        )
    });
    let (pixel_codes, reset_code) = pulses.as_chunks_mut::<24>();
    for (pixel, codes) in output.iter().zip(pixel_codes) {
        let rgb = [pixel.r, pixel.g, pixel.b];
        for (channel, codes) in LED_COLOR_ORDER
            .into_iter()
            .zip(codes.as_chunks_mut::<8>().0)
        {
            for (bit, code) in codes.iter_mut().rev().enumerate() {
                *code = bits[usize::from((rgb[channel] >> bit) & 1)];
            }
        }
    }
    let reset_half = (LED_RESET_US / 2 * mhz) as u16;
    reset_code[0] = PulseCode::new(Low, reset_half, Low, reset_half);

    // Keep the short RMT refill window from being preempted by radio work.
    match critical_section::with(|_| strip.transmit(pulses)) {
        Ok(()) => ota::LED_READY.store(true, core::sync::atomic::Ordering::Relaxed),
        Err(err) => error!("LED write failed: {:?}", err),
    }
}

#[cfg(feature = "wifi")]
fn start_wifi(
    spawner: Spawner,
    radio: esp_hal::peripherals::WIFI<'static>,
    settings: &esp32_led_mqtt::device_config::DeviceConfig,
) -> Option<embassy_net::iface::Iface<'static>> {
    if settings.wifi_ssid.is_empty() {
        warn!("Wi-Fi profile required; provision over USB");
        return None;
    }
    // A warm rollback leaves the 802.15.4 MAC in the modem domain.
    let modem = esp_hal::peripherals::MODEM_SYSCON::regs();
    modem
        .modem_rst_conf()
        .modify(|_, w| w.rst_zbmac().set_bit());
    modem
        .modem_rst_conf()
        .modify(|_, w| w.rst_zbmac().clear_bit());
    let authentication = match settings.wifi_auth {
        esp32_led_mqtt::device_config::WifiAuth::Open => wifi::AuthenticationMethodConfig::Open,
        esp32_led_mqtt::device_config::WifiAuth::Wpa2Personal => {
            wifi::AuthenticationMethodConfig::Wpa2Personal(
                settings
                    .wifi_password
                    .as_str()
                    .try_into()
                    .expect("validated password"),
            )
        }
    };
    let station_config = Config::Station(
        StationConfig::default()
            .with_ssid(
                settings
                    .wifi_ssid
                    .as_str()
                    .try_into()
                    .expect("validated SSID"),
            )
            .with_authentication(authentication),
    );
    let mut controller = WifiController::new(
        radio,
        ControllerConfig::default().with_initial_config(station_config),
    )
    .expect("failed to initialize Wi-Fi controller");
    controller
        .set_max_tx_power(40)
        .expect("failed to limit Wi-Fi TX power");
    controller
        .set_power_saving(PowerSaveMode::Minimum)
        .expect("failed to enable Wi-Fi power saving");
    let wifi_interface = Interface::station();

    let rng = esp_hal::rng::Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());
    let (stack, runner) = embassy_net::Stack::new(
        mk_static!(StackStorage<'static>, StackStorage::new()),
        &PACKET_POOL,
        seed,
    );
    let iface = stack
        .add_iface_borrowed(mk_static!(Interface, wifi_interface))
        .expect("interface slot");
    iface
        .set_dhcpv4(Some(Default::default()))
        .expect("Wi-Fi is an Ethernet medium");
    iface
        .set_slaac(Some(Default::default()))
        .expect("Wi-Fi is an Ethernet medium");

    spawner.spawn(connection_task(controller).unwrap());
    spawner.spawn(net_task(runner).unwrap());
    Some(iface)
}

#[cfg(feature = "wifi")]
#[embassy_executor::task]
async fn connection_task(mut controller: WifiController<'static>) {
    loop {
        info!("Connecting Wi-Fi");
        match controller.connect_async().await {
            Ok(info) => {
                info!("Wi-Fi connected: {:?}", info);
                let info = controller.wait_for_disconnect_async().await.ok();
                warn!("Wi-Fi disconnected: {:?}", info);
            }
            Err(err) => warn!("Wi-Fi connection failed: {:?}", err),
        }

        Timer::after(Duration::from_secs(5)).await;
    }
}

#[cfg(feature = "wifi")]
#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static>) {
    runner.run().await;
}

/// Resolves literals or DNS records for the selected radio backend.
#[cfg(feature = "_control")]
async fn resolve(
    iface: embassy_net::iface::Iface<'static>,
    host: &str,
) -> Result<embassy_net::wire::IpAddr, &'static str> {
    use embassy_net::dns::DnsQueryType;
    use embassy_time::with_timeout;

    if let Ok(address) = host.parse() {
        if cfg!(feature = "thread") && matches!(address, embassy_net::wire::IpAddr::V4(_)) {
            return Err("ipv6_required");
        }
        return Ok(address);
    }
    let mut result = Err("dns");
    let kinds = if cfg!(feature = "thread") {
        &[DnsQueryType::Aaaa][..]
    } else {
        &[DnsQueryType::A, DnsQueryType::Aaaa]
    };
    for &kind in kinds {
        result = match with_timeout(Duration::from_secs(15), iface.stack().dns_query(host, kind))
            .await
        {
            Err(_) => Err("dns_timeout"),
            Ok(Ok(addresses)) => addresses.first().copied().ok_or("dns"),
            Ok(Err(_)) => Err("dns"),
        };
        if result.is_ok() {
            break;
        }
    }
    result
}
