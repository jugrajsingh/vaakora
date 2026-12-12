pub mod backend;
pub mod manager;
pub mod playback;
pub use manager::TtsManager;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TtsError {
    #[error("tts.errors.clipboard")]
    Clipboard,
    #[error("tts.errors.cancelled")]
    Cancelled,
    #[error(transparent)]
    Device(#[from] handy_tts_core::device::DeviceError),
    #[error("tts.errors.unknownModel")]
    Model,
    #[error("tts.errors.notDownloaded")]
    NotDownloaded,
    #[error("tts.errors.localIo")]
    Read,
    #[error("tts.errors.invalidVoice")]
    Voice,
    #[error("tts.errors.start")]
    Start,
    #[error("tts.errors.worker")]
    Worker,
    #[error("tts.errors.busy")]
    Busy,
    #[error("tts.errors.protocol")]
    Protocol,
    #[error("tts.errors.memory")]
    Memory,
    #[error("tts.errors.failed")]
    Failed,
    #[error("tts.errors.audio")]
    Audio,
    #[error("tts.errors.generic")]
    Generic,
}
pub fn memory_available() -> Result<u64, TtsError> {
    handy_tts_core::memory::available_bytes().map_err(|_| TtsError::Memory)
}
pub fn unload_after(
    timeout: crate::settings::ModelUnloadTimeout,
) -> handy_tts_core::lifecycle::UnloadAfter {
    use crate::settings::ModelUnloadTimeout::*;
    use handy_tts_core::lifecycle::UnloadAfter;
    use std::time::Duration;
    match timeout {
        Never => UnloadAfter::Never,
        Immediately => UnloadAfter::Immediately,
        Min2 => UnloadAfter::Idle(Duration::from_secs(120)),
        Min5 => UnloadAfter::Idle(Duration::from_secs(300)),
        Min10 => UnloadAfter::Idle(Duration::from_secs(600)),
        Min15 => UnloadAfter::Idle(Duration::from_secs(900)),
        Hour1 => UnloadAfter::Idle(Duration::from_secs(3600)),
        Sec15 => UnloadAfter::Idle(Duration::from_secs(15)),
    }
}
pub mod session;

pub mod capture;
pub mod clipboard;

pub mod commands;
pub mod history;
pub mod history_commands;
pub mod preparation;
pub mod service;
pub mod vocabulary;
pub mod vocabulary_commands;
pub mod vocabulary_store;
pub mod voice_check;
pub mod window;
