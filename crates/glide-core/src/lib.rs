#![recursion_limit = "256"]
//! glide-core: everything in Glide that does not touch the operating system.
//!
//! The Windows app (`glide-app`) supplies a [`agent::Desktop`] implementation
//! (screen capture + SendInput) and a [`agent::Llm`] transport; this crate owns
//! the decisions: which screenshots to send, how to keep the context bounded,
//! how to parse and gate computer-use actions, when the UI has settled, and
//! when the user is speaking.

pub mod actions;
pub mod agent;
pub mod cancel;
pub mod canvas;
pub mod claude;
pub mod config;
pub mod context;
pub mod cost;
pub mod delta;
pub mod geometry;
pub mod imaging;
pub mod incremental;
pub mod incremental_corpus;
pub mod keys;
pub mod memory;
pub mod metrics;
pub mod observe;
pub mod perception;
pub mod prompts;
pub mod quick;
pub mod resolve;
pub mod responsive;
pub mod safety;
pub mod sentence;
pub mod settle;
pub mod tracker;
pub mod vad;
pub mod wake;

pub use cancel::{CancelToken, Generation};
