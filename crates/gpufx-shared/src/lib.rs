//! Bundles the crates the executables share into Rust dylibs (see Cargo.toml). An executable
//! depends on this crate next to the crates it uses and names it once (`use gpufx_shared as _;`), so
//! rustc takes those crates from gpufx_shared.dll and gpufx_shared_gpu.dll instead of linking them
//! statically.

pub use d3d12_backend;
pub use engine;
pub use gpufx_shared_gpu::gpufx_core;
pub use gpufx_text;
