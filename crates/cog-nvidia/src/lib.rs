//! Experimental NVIDIA CUDA Driver backend. Enable `cuda` explicitly to link
//! the host driver. The default workspace build does not require a GPU SDK.
//! Unsafe FFI is confined to this crate; see SAFETY.md for its trust contract.
#![deny(unsafe_op_in_unsafe_fn)]
#[cfg(feature = "cuda")]
mod driver;
#[cfg(feature = "cuda")]
pub use driver::NvidiaBackend;
