//! Integration test binary combining the inference test modules.

mod common;

#[path = "fixture.rs"]
mod fixture;
#[path = "frame_models.rs"]
mod frame_models;
#[path = "map.rs"]
mod map;
#[path = "providers.rs"]
mod providers;
#[path = "units.rs"]
mod units;
