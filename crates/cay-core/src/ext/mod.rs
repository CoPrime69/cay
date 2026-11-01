//! `cay.exe`'s side of the bridge pipe: who may talk on it. A connection is admitted only from a
//! binary in Cay's install folder, and only with a valid `hello` for a Chrome profile that exists;
//! then one session per profile carries requests to the extension (docs/architecture.md, "Bridge";
//! docs/protocol.md). Nothing here can run a skill.

use std::fmt;
use std::path::Path;

use cay_platform::{Conn, FrameError, Ipc, in_folder, read_frame};
use serde::Deserialize;

mod profiles;
mod session;
#[cfg(test)]
mod session_tests;

pub use profiles::ProfileMap;
pub use session::{ExtClient, ExtEvent, ExtSessions, Versions};

/// The wire protocol version this build speaks.
pub const PROTOCOL: u32 = 1;

/// The extension's first message. `Debug` hides the profile, which can name a person.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Hello {
    pub id: u64,
    pub ext: String,
    pub min_app: String,
    pub profile: String,
    pub chrome: String,
    pub caps: Vec<String>,
}

impl fmt::Debug for Hello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hello")
            .field("id", &self.id)
            .field("ext", &self.ext)
            .field("min_app", &self.min_app)
            .finish_non_exhaustive()
    }
}

/// Why a connection was dropped. It names no content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("the client is not a Cay binary")]
    ForeignClient,
    #[error("the client closed before hello")]
    Closed,
    #[error("bad frame: {0}")]
    Frame(FrameError),
    #[error("the first message is not a valid hello")]
    NotHello,
    #[error("hello names a profile that does not exist")]
    UnknownProfile,
}

/// The envelope fields checked before the rest of a hello is read.
#[derive(Deserialize)]
struct Envelope {
    v: u32,
    t: String,
}

/// Admits a new connection or refuses it; a refused one is dropped, which closes it. Run it off
/// `coord`: it blocks until the client's first frame.
pub fn admit(
    ipc: &dyn Ipc,
    mut conn: Conn,
    install_dir: &Path,
    profile_exists: impl Fn(&str) -> bool,
) -> Result<(Conn, Hello), Refused> {
    let image = ipc
        .client_image(&conn)
        .map_err(|_| Refused::ForeignClient)?;
    if !in_folder(&image, install_dir) {
        return Err(Refused::ForeignClient);
    }
    let frame = read_frame(&mut conn.reader)
        .map_err(Refused::Frame)?
        .ok_or(Refused::Closed)?;
    let hello = parse_hello(&frame, profile_exists)?;
    Ok((conn, hello))
}

/// One frame as a hello for a profile that exists.
fn parse_hello(frame: &[u8], profile_exists: impl Fn(&str) -> bool) -> Result<Hello, Refused> {
    let envelope: Envelope = serde_json::from_slice(frame).map_err(|_| Refused::NotHello)?;
    if envelope.v != PROTOCOL || envelope.t != "hello" {
        return Err(Refused::NotHello);
    }
    let hello: Hello = serde_json::from_slice(frame).map_err(|_| Refused::NotHello)?;
    if !profile_exists(&hello.profile) {
        return Err(Refused::UnknownProfile);
    }
    Ok(hello)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cay_platform::fakes::FakeIpc;
    use cay_platform::{Acl, BRIDGE_PIPE, Listener, MAX_FRAME, write_frame};
    use proptest::prelude::*;

    use super::*;

    const HELLO: &[u8] = br#"{"v":1,"id":1,"t":"hello","ext":"1.0.2","min_app":"1.0.0","profile":"Profile 2","chrome":"142.0.7444.59","caps":["read"]}"#;
    const DIR: &str = "C:/Cay";

    fn setup(image: &str) -> (FakeIpc, Listener) {
        let ipc = FakeIpc::default();
        ipc.state().client_image = PathBuf::from(image);
        let l = ipc.listen(BRIDGE_PIPE, Acl::CurrentUser).unwrap();
        (ipc, l)
    }

    /// Sends raw bytes, closes, and runs `admit` on the server end.
    fn with_bytes(image: &str, bytes: &[u8]) -> Result<Hello, Refused> {
        let (ipc, l) = setup(image);
        let mut client = ipc.connect(BRIDGE_PIPE).unwrap();
        std::io::Write::write_all(&mut client.writer, bytes).unwrap();
        drop(client);
        let conn = l.incoming.try_recv().unwrap();
        admit(&ipc, conn, Path::new(DIR), |p| p == "Profile 2").map(|(_, h)| h)
    }

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        write_frame(&mut v, payload).unwrap();
        v
    }

    const BRIDGE: &str = "C:/Cay/cay-bridge.exe";

    #[test]
    fn a_cay_binary_with_a_good_hello_is_admitted_and_its_connection_stays_usable() {
        let (ipc, l) = setup(BRIDGE);
        let mut client = ipc.connect(BRIDGE_PIPE).unwrap();
        write_frame(&mut client.writer, HELLO).unwrap();
        let conn = l.incoming.try_recv().unwrap();
        let (mut conn, hello) = admit(&ipc, conn, Path::new(DIR), |_| true).unwrap();
        assert_eq!(hello.profile, "Profile 2");
        write_frame(&mut conn.writer, b"reply").unwrap();
        assert_eq!(
            read_frame(&mut client.reader).unwrap().unwrap(),
            b"reply".to_vec()
        );
    }

    #[test]
    fn a_client_outside_the_install_folder_is_refused_before_it_is_read() {
        for image in [
            "C:/Other/cay-bridge.exe",
            "C:/Cay2/cay-bridge.exe",
            "D:/Cay/cay-bridge.exe",
            "C:/Cay",
            "",
        ] {
            assert_eq!(
                with_bytes(image, &framed(HELLO)),
                Err(Refused::ForeignClient),
                "{image}"
            );
        }
    }

    #[test]
    fn a_path_in_another_case_is_the_same_folder_and_an_empty_folder_admits_nobody() {
        let (ipc, l) = setup("c:/cay/CAY-BRIDGE.EXE");
        let mut client = ipc.connect(BRIDGE_PIPE).unwrap();
        write_frame(&mut client.writer, HELLO).unwrap();
        let conn = l.incoming.try_recv().unwrap();
        assert!(admit(&ipc, conn, Path::new(DIR), |_| true).is_ok());
        let (ipc, l) = setup(BRIDGE);
        let _client = ipc.connect(BRIDGE_PIPE).unwrap();
        let conn = l.incoming.try_recv().unwrap();
        assert_eq!(
            admit(&ipc, conn, Path::new(""), |_| true).map(|_| ()),
            Err(Refused::ForeignClient)
        );
    }

    #[test]
    fn an_unreadable_client_image_is_refused() {
        let (ipc, l) = setup(BRIDGE);
        drop(ipc.connect(BRIDGE_PIPE).unwrap());
        let conn = l.incoming.try_recv().unwrap();
        ipc.log
            .fail_next("client_image", cay_platform::PlatformError::Denied);
        assert_eq!(
            admit(&ipc, conn, Path::new(DIR), |_| true).map(|_| ()),
            Err(Refused::ForeignClient)
        );
    }

    #[test]
    fn anything_but_a_hello_first_is_refused() {
        for msg in [
            &br#"{"v":1,"id":1,"t":"event","kind":"nav"}"#[..],
            br#"{"v":2,"id":1,"t":"hello","ext":"1","min_app":"1","profile":"Profile 2","chrome":"1","caps":[]}"#,
            br#"{"v":1,"id":1,"t":"hello","profile":"Profile 2"}"#,
            br#"[1,2]"#,
            b"not json",
            b"\xff\xfe",
        ] {
            assert_eq!(with_bytes(BRIDGE, &framed(msg)), Err(Refused::NotHello));
        }
    }

    #[test]
    fn a_profile_that_does_not_exist_is_refused() {
        let other = String::from_utf8_lossy(HELLO).replace("Profile 2", "Nope");
        assert_eq!(
            with_bytes(BRIDGE, &framed(other.as_bytes())),
            Err(Refused::UnknownProfile)
        );
    }

    #[test]
    fn bad_frames_are_refused() {
        assert_eq!(with_bytes(BRIDGE, b""), Err(Refused::Closed));
        assert_eq!(
            with_bytes(BRIDGE, &[0, 0, 0, 0]),
            Err(Refused::Frame(FrameError::Empty))
        );
        assert_eq!(
            with_bytes(BRIDGE, &[1, 0]),
            Err(Refused::Frame(FrameError::Truncated))
        );
        let over = (MAX_FRAME as u32 + 1).to_le_bytes();
        assert_eq!(
            with_bytes(BRIDGE, &over),
            Err(Refused::Frame(FrameError::TooLarge { len: MAX_FRAME + 1 }))
        );
    }

    #[test]
    fn debug_hides_the_profile() {
        let hello = with_bytes(BRIDGE, &framed(HELLO)).unwrap();
        assert!(!format!("{hello:?}").contains("Profile"));
    }

    proptest! {
        /// Any bytes from a client: a refusal, never a panic, and only a real hello is admitted.
        #[test]
        fn arbitrary_bytes_are_refused_without_panic(
            bytes in prop::collection::vec(any::<u8>(), 0..200),
        ) {
            prop_assert!(with_bytes(BRIDGE, &bytes).is_err());
            prop_assert!(with_bytes(BRIDGE, &framed_or_skip(&bytes)).is_err());
        }
    }

    fn framed_or_skip(bytes: &[u8]) -> Vec<u8> {
        if bytes.is_empty() {
            Vec::new()
        } else {
            framed(bytes)
        }
    }
}
