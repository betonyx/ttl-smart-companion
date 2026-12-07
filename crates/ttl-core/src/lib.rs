//! Headless microkernel orchestrator for TTL Smart Companion.
//!
//! `ttl-core` has zero UI dependencies and can run completely headless for
//! integration tests, CLI replay benchmarks, and CI verification.

mod addon_bridge;
mod bridge_server;
pub mod bus;
mod commands;
mod crm_sync;
pub mod error;
mod ingest_router;
pub mod kernel;
pub mod pipeline;
pub mod profiles;
pub mod recorder;
pub mod replayer;
pub mod rules;
pub mod synthetic;

pub use bus::{EVENT_BUS_CAPACITY, EventBus};
pub use error::{CoreError, CoreResult};
pub use kernel::{COMMAND_CHANNEL_CAPACITY, CoreHandle, CoreKernel, CoreStatusSnapshot};
pub use pipeline::{PipelineModContext, enrich_event_with_crm, run_automod_pipeline};
pub use profiles::{
    PROFILE_HYSTERESIS_DEBOUNCE, ProfileEngine, ProfileSwitchEvent, SafeProcessScanner,
};
pub use recorder::{SessionRecorder, list_session_files};
pub use replayer::{
    MAX_REPLAY_SPEED, MIN_REPLAY_SPEED, ReplaySummary, SessionReplayer, clamp_replay_speed,
};
pub use rules::{DispatchedRuleAction, RuleEngine, schedule_obs_source_auto_revert};
pub use synthetic::SyntheticEmitter;
