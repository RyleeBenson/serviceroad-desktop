//! Service Road Pro, device side (phase 1: ask and fetch).
//!
//! The agent loop runs on the Ops server. This crate is what runs on the
//! company PC when the server relays a device tool call: it checks the call
//! against the company's folder policy, runs it, and records it in a local
//! audit queue that is uploaded to Ops in order. See docs/pro-phase1-plan.md.
//!
//! Nothing here talks to the network or a model.

pub mod audit;
pub mod command;
pub mod desk;
pub mod local;
pub mod paths;
pub mod policy;
pub mod scan;
pub mod secrets;
pub mod tools;

pub use paths::{check, Checked, Denied, Want};
pub use policy::{Access, Placeholders, Policy, ResolvedPolicy};
