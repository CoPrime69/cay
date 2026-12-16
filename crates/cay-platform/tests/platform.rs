use std::path::PathBuf;
use std::time::SystemTime;

use cay_platform::{
    Badge, Capabilities, ClipSnapshot, Element, Platform, PlatformError, Rect, RecycleError,
    RecycleReceipt, Scene, Toast, View,
};

#[test]
fn platform_is_send_and_sync() {
    // Built in main.rs, moved to `coord`, and shared by reference with the task workers.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Platform>();
}

#[test]
fn platform_error_is_std_error_with_text() {
    let e: Box<dyn std::error::Error> = Box::new(PlatformError::Os(5));
    assert_eq!(e.to_string(), "os error 5");
    assert_eq!(PlatformError::NeedsConsent.to_string(), "needs consent");
    assert_eq!(PlatformError::Cancelled.to_string(), "cancelled");
}

#[test]
fn debug_output_leaves_out_what_the_user_saw_or_kept() {
    let shown = [
        format!(
            "{:?}",
            Element {
                role: "button".into(),
                name: "Send to Mom".into(),
                ..Element::default()
            }
        ),
        format!(
            "{:?}",
            Scene {
                version: 1,
                status: "WhatsApp Mom".into(),
                hint: "WhatsApp Mom".into(),
                view: View::Thinking {
                    transcript: "WhatsApp Mom".into(),
                },
                ..Scene::default()
            }
        ),
        format!(
            "{:?}",
            Badge {
                label: "Mom".into(),
                rect: Rect::default()
            }
        ),
        format!(
            "{:?}",
            RecycleReceipt {
                items: vec![(PathBuf::from("C:/Mom/notes.txt"), SystemTime::UNIX_EPOCH)],
                size: 3,
            }
        ),
        format!(
            "{:?} {}",
            RecycleError {
                cause: PlatformError::NotFound,
                left_in_bin: RecycleReceipt {
                    items: vec![(PathBuf::from("C:/Mom/notes.txt"), SystemTime::UNIX_EPOCH)],
                    size: 3,
                },
            },
            RecycleError {
                cause: PlatformError::NotFound,
                left_in_bin: RecycleReceipt {
                    items: vec![(PathBuf::from("C:/Mom/notes.txt"), SystemTime::UNIX_EPOCH)],
                    size: 3,
                },
            }
        ),
        format!(
            "{:?}",
            ClipSnapshot {
                text: Some("Mom's number".into()),
                image: None,
            }
        ),
        format!(
            "{:?}",
            Toast {
                title: "Sent".into(),
                body: "to Mom".into(),
            }
        ),
    ];
    for s in shown {
        assert!(!s.contains("Mom"), "{s}");
    }
}

#[test]
fn capabilities_default_to_none() {
    let c = Capabilities::default();
    assert!(!c.uia && !c.aec_query && !c.console_attach);
}
