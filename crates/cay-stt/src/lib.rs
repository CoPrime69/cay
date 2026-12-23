//! The speech worker's library: the pipe protocol it speaks with `cay.exe`, romanising, Cay's voice and
//! its own memory reading. The worker never touches the network and never writes audio to disk.

#![deny(unsafe_code)]

pub mod proto;
pub mod rss;
pub mod voice;
pub mod xlit;
