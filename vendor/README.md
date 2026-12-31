# Changed libraries

## nikon-he

Decodes Nikon's High Efficiency raws. Made for Latent from LibRaw (LGPL 2.1 or CDDL 1.0), so it is a crate of its own
that knows nothing of Latent. See [nikon-he/README.md](nikon-he/README.md).

## wgpu-core

`wgpu-core` is version 30.0.2 from crates.io (MIT or Apache 2.0) with one change in `configure_surface` in
`src/device/resource.rs`, marked with "Latent:". `Cargo.lock` and `Cargo.toml.orig` are left out.

`Surface::configure` failed when another thread gave the graphics card something to do in the same moment, and eframe
stops the program then. It also lost the answers of `map_async`
([gfx-rs/wgpu#11111](https://github.com/gfx-rs/wgpu/issues/11111)). Version 31 has both fixed, but eframe 0.38 needs 30.
The test `the_window_can_change_its_size_while_something_is_computed` in `src/mac.rs` fails without the change.

Once eframe uses wgpu 31: delete this folder and `[patch.crates-io]` in `Cargo.toml`.
