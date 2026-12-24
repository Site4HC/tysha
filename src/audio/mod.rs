//! Everything that touches sound: 48 kHz mono samples between -1 and 1.

pub mod denoiser;
pub mod devices;
pub mod drift;
pub mod engine;
pub mod framer;
pub mod latency;
pub mod meter;
pub mod offline;
pub mod pipeline;
pub mod priority;
pub mod probe;
pub mod wav;

pub const SAMPLE_RATE: u32 = 48_000;
