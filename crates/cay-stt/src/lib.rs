//! The speech worker's library: the pipe protocol it speaks with `cay.exe` and its own memory
//! reading. The worker never touches the network and never writes audio to disk.

#![deny(unsafe_code)]

pub mod proto;
pub mod rss;
pub mod xlit;
