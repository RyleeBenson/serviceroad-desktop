//! macOS: show the page's `alert()`, `confirm()` and `prompt()` as native
//! dialogs.
//!
//! WKWebView only shows these when its UI delegate answers them, and wry's
//! delegate (wry 0.58) answers file uploads, camera permission and new windows
//! only. Without this, `prompt()` returns null and `confirm()` false straight
//! away, so Ops actions that ask first (Void on a ticket, a quote or an
//! invoice) silently do nothing. Windows (WebView2) shows its own dialogs.
//!
//! The three methods are added to wry's delegate class at runtime (it doesn't
//! define them, so nothing of wry's is replaced), then the delegate is set
//! again so WebKit re-reads what it can answer. WebKit keeps the page's script
//! paused until the completion handler runs, so the page gets its answer just
//! as it would in a browser.
//!
//! `window.close()` works the same way: WebKit asks the delegate to close the
//! window (`webViewDidClose:`) and wry doesn't answer that either, so a
//! sign-in window Ops opened could never close itself. It is answered here
//! for the windows a page opened (viewers); the main window is left alone, so
//! a page can't hide it.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicPtr, Ordering};

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, ffi, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// NSAlertFirstButtonReturn: the first button added (OK).
const FIRST_BUTTON: isize = 1000;

/// The main window's WKWebView, which `window.close()` never closes.
static MAIN: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());

/// Hooks up the dialogs for one WKWebView. Call on the main thread.
///
/// # Safety
/// `webview` must be a live WKWebView.
pub unsafe fn install(webview: *mut c_void) {
    let wk = webview as *mut AnyObject;
    if wk.is_null() {
        return;
    }
    // The first web view hooked up is the main window's.
    let _ = MAIN.compare_exchange(std::ptr::null_mut(), wk, Ordering::Relaxed, Ordering::Relaxed);
    let delegate: *mut AnyObject = msg_send![wk, UIDelegate];
    if delegate.is_null() {
        return;
    }
    let cls = (*delegate).class() as *const AnyClass as *mut AnyClass;
    let block_args_alert = c"v@:@@@@?";
    let block_args_prompt = c"v@:@@@@@?";
    add(
        cls,
        sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
        std::mem::transmute::<AlertFn, Imp>(alert as AlertFn),
        block_args_alert,
    );
    add(
        cls,
        sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
        std::mem::transmute::<ConfirmFn, Imp>(confirm as ConfirmFn),
        block_args_alert,
    );
    add(
        cls,
        sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:),
        std::mem::transmute::<PromptFn, Imp>(prompt as PromptFn),
        block_args_prompt,
    );
    add(
        cls,
        sel!(webViewDidClose:),
        std::mem::transmute::<CloseFn, Imp>(did_close as CloseFn),
        c"v@:@",
    );
    // WebKit notes which methods the delegate has when it is set; set it again
    // so it sees the new ones. wry keeps its own strong reference to the
    // delegate, so the brief nil doesn't release it.
    let _: () = msg_send![wk, setUIDelegate: std::ptr::null_mut::<AnyObject>()];
    let _: () = msg_send![wk, setUIDelegate: delegate];
}

/// Adds a method if the class doesn't already have one by that name (a later
/// wry that answers these itself keeps its own).
unsafe fn add(cls: *mut AnyClass, name: Sel, imp: Imp, types: &CStr) {
    let _ = ffi::class_addMethod(cls, name, imp, types.as_ptr() as *const c_char);
}

type AlertFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSString, *mut AnyObject, &Block<dyn Fn()>);
type ConfirmFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSString, *mut AnyObject, &Block<dyn Fn(Bool)>);
type PromptFn = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut NSString,
    *mut NSString,
    *mut AnyObject,
    &Block<dyn Fn(*mut NSString)>,
);

type CloseFn = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);

/// The page called `window.close()` and WebKit allowed it (only a window a
/// script opened). Close its window the normal way, so Tauri sees it go.
unsafe extern "C-unwind" fn did_close(_this: *mut AnyObject, _cmd: Sel, webview: *mut AnyObject) {
    if webview.is_null() || webview == MAIN.load(Ordering::Relaxed) {
        return;
    }
    let window: *mut AnyObject = msg_send![webview, window];
    if !window.is_null() {
        let _: () = msg_send![window, performClose: std::ptr::null_mut::<AnyObject>()];
    }
}

/// A modal alert with the page's message as its heading and the given
/// buttons, in order (the first is the default, Return).
unsafe fn new_alert(message: *mut NSString, buttons: &[&str]) -> Retained<AnyObject> {
    let a: Retained<AnyObject> = msg_send![class!(NSAlert), new];
    let text = if message.is_null() { NSString::from_str("") } else { Retained::retain(message).unwrap() };
    let _: () = msg_send![&*a, setMessageText: &*text];
    for b in buttons {
        let _: *mut AnyObject = msg_send![&*a, addButtonWithTitle: &*NSString::from_str(b)];
    }
    a
}

unsafe extern "C-unwind" fn alert(
    _this: *mut AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: *mut NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn()>,
) {
    let a = new_alert(message, &["OK"]);
    let _: isize = msg_send![&*a, runModal];
    done.call(());
}

unsafe extern "C-unwind" fn confirm(
    _this: *mut AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: *mut NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn(Bool)>,
) {
    let a = new_alert(message, &["OK", "Cancel"]);
    let r: isize = msg_send![&*a, runModal];
    done.call((Bool::new(r == FIRST_BUTTON),));
}

unsafe extern "C-unwind" fn prompt(
    _this: *mut AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: *mut NSString,
    default_text: *mut NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn(*mut NSString)>,
) {
    let a = new_alert(message, &["OK", "Cancel"]);
    let initial = if default_text.is_null() { NSString::from_str("") } else { Retained::retain(default_text).unwrap() };
    let field: Retained<AnyObject> = msg_send![class!(NSTextField), textFieldWithString: &*initial];
    let _: () = msg_send![&*field, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(320.0, 24.0))];
    let _: () = msg_send![&*a, setAccessoryView: &*field];
    let window: *mut AnyObject = msg_send![&*a, window];
    let _: () = msg_send![window, setInitialFirstResponder: &*field];
    let r: isize = msg_send![&*a, runModal];
    if r == FIRST_BUTTON {
        let value: Retained<NSString> = msg_send![&*field, stringValue];
        done.call((Retained::as_ptr(&value) as *mut NSString,));
    } else {
        done.call((std::ptr::null_mut(),));
    }
}
