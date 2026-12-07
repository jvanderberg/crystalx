// SPDX-License-Identifier: MIT
//! Core crystalX library: the X11 server, rasteriser, fonts, keyboard map,
//! shared UI drawing, and the WebAssembly tabbed front end.

pub mod colors;
pub mod draw;
pub mod font;
pub mod keymap;
pub mod platform;
pub mod png;
pub mod proto;
pub mod raster;
pub mod render;
pub mod server;
pub mod ui;
pub mod visual;
pub mod web_app;
pub mod web_host;
pub mod web_proto;
pub mod web_term;
pub mod window;
pub mod xext;
pub mod xkb;
