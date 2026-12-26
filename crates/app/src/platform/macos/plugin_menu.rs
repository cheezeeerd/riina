use block2::RcBlock;
use objc2::{MainThreadMarker, rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSApplication, NSMenu, NSMenuDidBeginTrackingNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSString};
use slint::ComponentHandle;
use std::ptr::NonNull;

pub(crate) struct MacPluginMenuObserver {
    notification_center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl MacPluginMenuObserver {
    pub(crate) fn new(
        window: &crate::PlayerWindow,
        host: crate::plugin_host::PluginHostHandle,
    ) -> Self {
        // Slint creates the native window after the plugin host is installed.
        let player = window.as_weak();
        let notification_center = NSNotificationCenter::defaultCenter();
        let menu_title = window
            .global::<riina_ui::ApplicationMenuText>()
            .get_plugin_title();
        let menu_title = NSString::from_str(&menu_title);
        let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
            let Some(main_thread) = MainThreadMarker::new() else {
                return;
            };
            // SAFETY: the callback receives a live notification for this call.
            let Some(menu_object) = (unsafe { notification.as_ref() }).object() else {
                return;
            };
            let Ok(menu) = menu_object.downcast::<NSMenu>() else {
                return;
            };
            if !menu.title().isEqualToString(&menu_title) {
                return;
            }

            // Slint installs the active player's menu on NSApp. Multiple player
            // windows therefore observe the same notification; only the key
            // window owning this observer may refresh its player-scoped plugins.
            let application = NSApplication::sharedApplication(main_thread);
            if let Some(active) = application.keyWindow()
                && let Some(player) = player.upgrade()
                && let Some(owner) = super::fullscreen::native_window(player.window())
                && std::ptr::eq(&*active, &*owner)
            {
                // The menu can finish tracking while its plugin host is shutting down.
                let _ = host.notify_menu_update();
            }
        });
        // SAFETY: AppKit's menu-tracking notification is posted during main-thread
        // menu interaction; the block touches AppKit only after checking that thread.
        let observer = unsafe {
            notification_center.addObserverForName_object_queue_usingBlock(
                Some(NSMenuDidBeginTrackingNotification),
                None,
                None,
                &block,
            )
        };
        Self {
            notification_center,
            observer,
        }
    }
}

impl Drop for MacPluginMenuObserver {
    fn drop(&mut self) {
        // SAFETY: the token was returned by this notification center and is retained here.
        unsafe {
            self.notification_center
                .removeObserver(self.observer.as_ref());
        }
    }
}
