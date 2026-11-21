//! Serializes settings jobs and firmware updates on one flash driver.

use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "_control")]
use crate::ota::Request;
use embassy_net::iface::Iface;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, mutex::Mutex, signal::Signal};
use embassy_time::Timer;
use esp_bootloader_esp_idf::partitions;
use esp_hal::{
    Blocking,
    flash::Flash,
    peripherals::{FLASH, TIMG0},
    timer::timg::{MwdtStage, MwdtStageAction, Wdt},
};
use esp32_led_mqtt::word_flash::{ByteFlash, WORD_SIZE, WordFlash};
use esp32_led_mqtt::{device_config, provisioning::Command};

use crate::{config, ota};

#[allow(
    clippy::large_enum_variant,
    reason = "one bounded in-flight job owns its data without heap allocation"
)]
pub enum Job {
    #[cfg(feature = "_control")]
    Ota(Request),
    Config(Command),
    #[cfg(feature = "coap")]
    CoapClients(esp32_led_mqtt::coap_api::ClientList),
    #[cfg(feature = "coap")]
    StoredConfig(device_config::DeviceConfig),
    #[cfg(feature = "coap")]
    Reboot,
    /// A firmware upload holds a `Lease`. This job only supervises it.
    #[cfg(feature = "coap")]
    SuperviseUpload,
}

/// Set while the owner can accept a job. Stays clear after an unhealthy boot.
static IDLE: AtomicBool = AtomicBool::new(false);
static JOB: Signal<CriticalSectionRawMutex, Job> = Signal::new();

/// Claims the single job slot; on success the caller must `queue` exactly one job.
pub fn try_claim() -> bool {
    IDLE.compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

pub fn queue(job: Job) {
    JOB.signal(job);
}

pub const SLOT_SIZE: u32 = 0x1f0000;
pub type RawFlash = Flash<'static, Blocking>;
pub type SharedFlash = Mutex<CriticalSectionRawMutex, RawFlash>;
pub type FlashStorage<'a> = ByteFlash<EspFlash<'a>>;

pub fn settings_storage(flash: &mut RawFlash) -> FlashStorage<'_> {
    ByteFlash(EspFlash(flash))
}

#[cfg(feature = "coap")]
pub enum UploadEvent {
    Progress,
    Finished { activated: bool },
}

#[cfg(feature = "coap")]
pub static UPLOAD_EVENT: Signal<CriticalSectionRawMutex, UploadEvent> = Signal::new();

pub fn arm_watchdog(wdt: &mut Wdt<TIMG0<'static>>, seconds: u64) {
    wdt.set_timeout(
        MwdtStage::Stage0,
        esp_hal::time::Duration::from_secs(seconds),
    );
    wdt.set_stage_action(MwdtStage::Stage0, MwdtStageAction::ResetSystem);
    wdt.feed();
    wdt.enable();
}

/// Gives the settings store absolute addresses while confining writes to device_config.
pub struct EspFlash<'a>(&'a mut RawFlash);

#[derive(Debug)]
pub enum EspFlashError {
    Driver(#[expect(dead_code, reason = "kept for Debug output")] esp_hal::flash::Error),
    OutsideSettings,
}

impl EspFlash<'_> {
    fn writable(&self, from: u32, to: u32) -> Result<(), EspFlashError> {
        let settings = device_config::PARTITION;
        if from < settings.start || to > settings.end {
            return Err(EspFlashError::OutsideSettings);
        }
        Ok(())
    }
}

impl WordFlash for EspFlash<'_> {
    type Error = EspFlashError;

    fn capacity(&self) -> u32 {
        self.0.capacity() as u32
    }

    fn read_words(&mut self, offset: u32, words: &mut [u32]) -> Result<(), EspFlashError> {
        self.0.read(offset, words).map_err(EspFlashError::Driver)
    }

    fn write_words(&mut self, offset: u32, words: &[u32]) -> Result<(), EspFlashError> {
        self.writable(offset, offset + words.len() as u32 * WORD_SIZE)?;
        // SAFETY: device_config is outside the memory-mapped application slots.
        unsafe { self.0.write(offset, words) }.map_err(EspFlashError::Driver)
    }

    fn erase_sectors(&mut self, from: u32, to: u32) -> Result<(), EspFlashError> {
        self.writable(from, to)?;
        // SAFETY: as in `write_words`.
        unsafe { self.0.erase(from, to) }.map_err(EspFlashError::Driver)
    }
}

/// Check the layout before granting either the settings store or OTA write access.
pub fn open(peripheral: FLASH<'static>) -> (RawFlash, Result<(), &'static str>) {
    let mut flash = Flash::new(peripheral, esp_hal::flash::Config::default())
        .expect("the flash chip is identified by the bootloader");
    let mut buffer = [0; 512];
    let layout = partitions::read_partition_table(&mut flash, &mut buffer)
        .map_err(|_| "partition_table")
        .and_then(|table| check_layout(&table));
    (flash, layout)
}

fn check_layout(table: &partitions::PartitionTable<'_>) -> Result<(), &'static str> {
    use esp_bootloader_esp_idf::partitions::{
        AppPartitionSubType as App, DataPartitionSubType as Data, PartitionType as Type,
    };

    let config = device_config::PARTITION;
    let expected = [
        (Type::App(App::Ota0), 0x10000, SLOT_SIZE),
        (Type::App(App::Ota1), 0x200000, SLOT_SIZE),
        (Type::Data(Data::Ota), 0xd000, 0x2000),
        (
            Type::Data(Data::Undefined),
            config.start,
            config.end - config.start,
        ),
    ];
    for (kind, offset, size) in expected {
        let part = table
            .find_partition(kind)
            .map_err(|_| "partition_table")?
            .ok_or("missing_partition")?;
        if part.offset() != offset || part.len() != size {
            return Err("partition_layout");
        }
    }
    // OTA alternates between exactly two slots; there is no factory image.
    if table
        .iter()
        .filter(|p| matches!(p.partition_type(), Type::App(_)))
        .count()
        != 2
    {
        return Err("partition_layout");
    }
    Ok(())
}

#[embassy_executor::task]
pub async fn task(
    iface: Option<Iface<'static>>,
    flash: &'static SharedFlash,
    mut wdt: Wdt<TIMG0<'static>>,
    layout: Result<(), &'static str>,
    download: ota::DownloadContext,
    control_required: bool,
) {
    let result = match layout {
        Ok(()) => ota::init(flash).await.ok_or("bootloader_state"),
        Err(reason) => Err(reason),
    };
    let ota = match result {
        Ok(ota) => ota,
        Err(reason) => {
            ota::status("disabled", reason, 0);
            wdt.disable();
            return;
        }
    };
    ota::run(
        ota,
        ota::install,
        serve(iface, flash, wdt, download, control_required),
    )
    .await;
}

async fn serve(
    iface: Option<Iface<'static>>,
    flash: &'static SharedFlash,
    mut wdt: Wdt<TIMG0<'static>>,
    download: ota::DownloadContext,
    control_required: bool,
) {
    ota::prove_health(iface, control_required).await;
    wdt.disable();
    #[cfg(feature = "_control")]
    let client = ota::client(iface, download);
    #[cfg(not(feature = "_control"))]
    let () = download;
    #[cfg_attr(not(feature = "_control"), allow(clippy::never_loop))]
    loop {
        IDLE.store(true, Ordering::Release);
        match JOB.wait().await {
            #[cfg(feature = "_control")]
            Job::Ota(request) => {
                if let Some(client) = &client {
                    arm_watchdog(&mut wdt, ota::DOWNLOAD_WATCHDOG_SECONDS);
                    if ota::update(client, &request).await {
                        core::future::pending::<()>().await;
                    }
                    wdt.disable();
                }
            }
            Job::Config(command) => {
                arm_watchdog(&mut wdt, 30);
                let mut raw = flash.lock().await;
                config::handle(&mut settings_storage(&mut raw), command).await;
                // A failed write may have committed, so reload the stored settings at boot.
                Timer::after_millis(250).await;
                esp_hal::system::software_reset();
            }
            #[cfg(feature = "coap")]
            Job::StoredConfig(settings) => {
                arm_watchdog(&mut wdt, 30);
                let mut raw = flash.lock().await;
                config::save_stored_config(&mut settings_storage(&mut raw), settings).await;
                wdt.disable();
            }
            #[cfg(feature = "coap")]
            Job::CoapClients(clients) => {
                arm_watchdog(&mut wdt, 30);
                let mut raw = flash.lock().await;
                crate::coap::save_clients(&mut settings_storage(&mut raw), clients).await;
                wdt.disable();
            }
            #[cfg(feature = "coap")]
            Job::Reboot => {
                Timer::after_millis(250).await;
                esp_hal::system::software_reset();
            }
            #[cfg(feature = "coap")]
            Job::SuperviseUpload => {
                // The worker releases abandoned uploads before this watchdog resets us.
                arm_watchdog(&mut wdt, mai_ota::coap::UPLOAD_TIMEOUT_MS / 1000 + 10);
                loop {
                    match UPLOAD_EVENT.wait().await {
                        UploadEvent::Progress => wdt.feed(),
                        UploadEvent::Finished { activated: false } => break,
                        UploadEvent::Finished { activated: true } => {
                            core::future::pending::<()>().await;
                        }
                    }
                }
                wdt.disable();
            }
        }
    }
}
