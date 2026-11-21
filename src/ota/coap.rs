use embassy_sync::mutex::MutexGuard;
use mai_ota::{Refusal, Uploader};

use super::{CriticalSectionRawMutex, EspUpload, UPLOAD, refusal, status};
use crate::flash::{self, Job, UPLOAD_EVENT, UploadEvent};

#[derive(Default)]
pub struct CoapUpload {
    upload: Option<MutexGuard<'static, CriticalSectionRawMutex, Option<EspUpload>>>,
    size: Option<u64>,
    last_percent: u8,
}

impl CoapUpload {
    fn upload(&mut self) -> Result<&mut EspUpload, Refusal> {
        self.upload
            .as_deref_mut()
            .and_then(Option::as_mut)
            .ok_or(Refusal::NotBegun)
    }

    fn finish(&mut self, activated: bool) {
        if self.upload.take().is_some() {
            UPLOAD_EVENT.signal(UploadEvent::Finished { activated });
        }
    }
}

impl Uploader for CoapUpload {
    fn capacity(&self) -> u32 {
        flash::SLOT_SIZE
    }

    fn begin(&mut self, size: Option<u64>) -> Result<(), Refusal> {
        self.abort();
        let mut guard = UPLOAD.try_lock().map_err(|_| Refusal::Unavailable)?;
        let upload = guard.as_mut().ok_or(Refusal::Unavailable)?;
        upload.begin(size)?;
        if !flash::try_claim() {
            upload.abort();
            return Err(Refusal::Unavailable);
        }
        flash::queue(Job::SuperviseUpload);
        self.upload = Some(guard);
        self.size = size.filter(|size| *size > 0);
        self.last_percent = 0;
        status("uploading", "", 0);
        Ok(())
    }

    async fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Refusal> {
        let result = self.upload()?.write(offset, bytes).await;
        if let Err(reason) = result {
            self.abort();
            status("failed", refusal(reason), 0);
        } else {
            UPLOAD_EVENT.signal(UploadEvent::Progress);
            if let Some(size) = self.size {
                let percent = ((offset + bytes.len()) as u64 * 100 / size) as u8;
                if percent / 10 != self.last_percent / 10 {
                    status("uploading", "", percent);
                    self.last_percent = percent;
                }
            }
        }
        result
    }

    async fn commit(&mut self) -> Result<(), Refusal> {
        let result = self.upload()?.commit().await;
        match result {
            Ok(()) => {
                self.finish(true);
                status("rebooting", "verified", 100);
            }
            Err(reason) => {
                self.abort();
                status("failed", refusal(reason), 0);
            }
        }
        result
    }

    fn abort(&mut self) {
        if let Ok(upload) = self.upload() {
            upload.abort();
            self.finish(false);
            status("failed", "aborted", 0);
        }
    }
}

impl Drop for CoapUpload {
    fn drop(&mut self) {
        self.abort();
    }
}
