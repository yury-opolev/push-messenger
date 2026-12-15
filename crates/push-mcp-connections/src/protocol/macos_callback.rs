#![allow(unsafe_code)]
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSURL};

type Callback = fn(Result<String, String>) -> !;

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the receiver is main-thread-only.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Callback]
    struct PushOAuthCallbackReceiver;

    // SAFETY: NSObjectProtocol has no additional safety requirements.
    unsafe impl NSObjectProtocol for PushOAuthCallbackReceiver {}

    // SAFETY: The method signature matches NSApplicationDelegate; no references escape.
    unsafe impl NSApplicationDelegate for PushOAuthCallbackReceiver {
        #[unsafe(method(application:openURLs:))]
        fn receive_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            let uri = if urls.count() == 1 {
                urls.objectAtIndex(0)
                    .absoluteString()
                    .filter(|value| value.length() <= 16 * 1024)
                    .map(|value| value.to_string())
                    .ok_or_else(|| "Invalid OAuth callback invocation.".to_owned())
            } else {
                Err("Invalid OAuth callback invocation.".to_owned())
            };
            (self.ivars())(uri)
        }
    }
);

impl PushOAuthCallbackReceiver {
    fn new(mtm: MainThreadMarker, callback: Callback) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(callback);
        // SAFETY: This is NSObject's designated initializer, with the correct signature.
        unsafe { msg_send![super(this), init] }
    }
}

/// Receive exactly one raw native URL without starting Tauri, its URL normalization,
/// logging, single-instance plugin, supervisor or credential store. The callback exits.
pub fn run_callback_receiver(callback: Callback) -> ! {
    let mtm = MainThreadMarker::new().unwrap_or_else(|| {
        callback(Err(
            "OAuth callback receiver requires the main thread.".into()
        ))
    });
    let _watchdog = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(10));
        eprintln!("push-agent-tray: OAuth callback reception timed out.");
        std::process::exit(1);
    });
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let receiver = PushOAuthCallbackReceiver::new(mtm, callback);
    application.setDelegate(Some(ProtocolObject::from_ref(&*receiver)));
    application.run();
    callback(Err("OAuth callback reception was cancelled.".into()))
}
