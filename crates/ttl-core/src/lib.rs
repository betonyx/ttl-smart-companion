//! Headless microkernel orchestrator for TTL Smart Companion.
//!
//! `ttl-core` has zero UI dependencies and can run completely headless for
//! integration tests, CLI replay benchmarks, and CI verification.

pub mod bus;
pub mod error;
pub mod kernel;
pub mod pipeline;
pub mod recorder;
pub mod replayer;
pub mod synthetic;

pub use bus::{EVENT_BUS_CAPACITY, EventBus};
pub use error::{CoreError, CoreResult};
pub use kernel::{COMMAND_CHANNEL_CAPACITY, CoreHandle, CoreKernel, CoreStatusSnapshot};
pub use pipeline::{PipelineModContext, enrich_event_with_crm, run_automod_pipeline};
pub use recorder::{SessionRecorder, list_session_files};
pub use replayer::{
    MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, ReplaySummary, SessionReplayer, clamp_replay_speed,
};
pub use synthetic::SyntheticEmitter;
