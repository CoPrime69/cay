use cay_platform::{Capabilities, Platform, PlatformError};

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
fn capabilities_default_to_none() {
    let c = Capabilities::default();
    assert!(!c.uia && !c.aec_query && !c.console_attach);
}
