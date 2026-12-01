//! gpufx-core built once as a dylib (see Cargo.toml). wgpu and naga, which it uses, come from
//! gpufx_shared_wgpu.dll and gpufx_shared_naga.dll.

pub use gpufx_core;
pub use gpufx_shared_wgpu::{naga, wgpu};
