# Patched copy of blade-graphics 0.7.1

Upstream source (MIT; see `LICENSE`) with one addition on Linux:
`Context::import_dma_buf`,
a storage buffer over a dma-buf another device filled (the Raspberry Pi's
HEVC decoder), so GPUI draws decoded video without the CPU copying it. It
enables `VK_EXT_external_memory_dma_buf` when the device has it, asks the
driver which memory types the dma-buf allows, and returns an error rather
than panicking when anything fails, so the caller falls back to copying.
Upstream's external-memory path neither enables that extension nor
recovers from a failed import.

It also adds `CommandEncoder::set_present_damage`: the areas a frame
changed, passed to the present through `VK_KHR_incremental_present` when
the device has it. Without it every present tells the compositor the whole
window changed, so screen sharing (VNC) re-encodes all of it each frame.

Changed files: `src/vulkan/init.rs` (the extensions), `src/vulkan/mod.rs`
(the device flags, the damage passed to the present),
`src/vulkan/resource.rs` (the import), `src/vulkan/command.rs` (the damage).

`Cargo.toml` allows three lints upstream's code trips with a current
compiler (deprecated calls, mixed lifetime syntax, unneeded `unsafe`): as a
path dependency it is checked with the workspace's warnings-as-errors,
which a registry crate never is.

Left out: `etc/ray-query.gif` (2 MB), which only the README shows.

Remove this directory and its `[patch.crates-io]` entry if upstream gains
an equivalent.
