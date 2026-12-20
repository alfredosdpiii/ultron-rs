//! Integration tests for `ultron-lanes` combined into one test binary.

mod common;

#[path = "idle_pool.rs"]
mod idle_pool;
#[path = "idle_sweep.rs"]
mod idle_sweep;
#[path = "kernel_pool.rs"]
mod kernel_pool;
#[path = "kernel_pool_real.rs"]
mod kernel_pool_real;
#[path = "pool_memory.rs"]
mod pool_memory;

#[path = "pbt_lanes.rs"]
mod pbt_lanes;
