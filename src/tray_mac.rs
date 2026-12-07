//! The macOS menu-bar icon: an `NSStatusItem` with a template image (two
//! screens, faded while disconnected) and an `NSMenu` of `tray::MENU`,
//! rebuilt each time it opens. Everything runs on the main thread: calls
//! from elsewhere queue their work on the main queue, which the settings
//! window's pump serves.

use crate::macos_objc::{self as oc, Id, Pool};
use crate::tray::{self, Item};
use crate::wind::{msg0, msg1, msg2, msg3, ns_string, objc_cls, objc_sel};
use core::ffi::c_void;
use std::cell::RefCell;

struct State {
    bar: *mut c_void,
    item: Id,
    menu: Id,
    target: Id,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The glyph's size in points (drawn at 2x for Retina).
const PT: f64 = 18.0;

#[repr(C)]
#[derive(Clone, Copy)]
struct NSSize {
    w: f64,
    h: f64,
}

pub fn start() {
    oc::on_main(core::ptr::null_mut(), start_main);
}

pub fn stop() {
    oc::on_main(core::ptr::null_mut(), stop_main);
}

pub fn refresh(_icon: bool) {
    oc::on_main(core::ptr::null_mut(), refresh_main);
}

extern "C" fn start_main(_: *mut c_void) {
    let _pool = Pool::new();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            *s = unsafe { create() };
        }
    });
    refresh_main(core::ptr::null_mut());
}

extern "C" fn stop_main(_: *mut c_void) {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().take() {
            unsafe {
                let _: () = msg1(st.bar, objc_sel(c"removeStatusItem:"), st.item.ptr());
            }
            drop((st.menu, st.target));
        }
    });
}

extern "C" fn refresh_main(_: *mut c_void) {
    let _pool = Pool::new();
    STATE.with(|s| {
        if let Some(st) = s.borrow().as_ref() {
            unsafe {
                set_image(st);
                let b = button(st);
                if !b.is_null() {
                    let _: () = msg1(b, objc_sel(c"setToolTip:"), ns_string(&tray::tip()));
                }
            }
        }
    });
}

unsafe fn button(st: &State) -> *mut c_void {
    unsafe { msg0(st.item.ptr(), objc_sel(c"button")) }
}

unsafe fn create() -> Option<State> {
    unsafe {
        let bar: *mut c_void = msg0(objc_cls(c"NSStatusBar"), objc_sel(c"systemStatusBar"));
        if bar.is_null() {
            return None;
        }
        // NSVariableStatusItemLength.
        let item = Id::retain(msg1(bar, objc_sel(c"statusItemWithLength:"), -1.0f64))?;
        let menu = oc::new_obj(objc_cls(c"NSMenu"))?;
        let _: () = msg1(menu.ptr(), objc_sel(c"setAutoenablesItems:"), 0i8);
        let cls = oc::make_class(
            c"SmoothKVMTrayTarget",
            &[c"NSMenuDelegate"],
            &[
                (c"act:", act as *const c_void, c"v@:@"),
                (c"menuNeedsUpdate:", needs_update as *const c_void, c"v@:@"),
            ],
        );
        let target = oc::new_obj(cls)?;
        let _: () = msg1(menu.ptr(), objc_sel(c"setDelegate:"), target.ptr());
        let _: () = msg1(item.ptr(), objc_sel(c"setMenu:"), menu.ptr());
        Some(State { bar, item, menu, target })
    }
}

unsafe fn set_image(st: &State) {
    unsafe {
        let b = button(st);
        if b.is_null() {
            return;
        }
        let n = (PT * 2.0) as u32;
        let rgba = tray::icon_rgba(n, tray::state().1, true);
        let Ok(png) = crate::pngfile::encode(n, n, crate::pngfile::Color::Rgba, &rgba) else { return };
        let data: *mut c_void = msg0::<*mut c_void>(objc_cls(c"NSData"), objc_sel(c"alloc"));
        let data: *mut c_void = msg2(data, objc_sel(c"initWithBytes:length:"), png.as_ptr(), png.len());
        let Some(data) = Id::owned(data) else { return };
        let img: *mut c_void = msg0(objc_cls(c"NSImage"), objc_sel(c"alloc"));
        let Some(img) = Id::owned(msg1(img, objc_sel(c"initWithData:"), data.ptr())) else { return };
        let _: () = msg1(img.ptr(), objc_sel(c"setSize:"), NSSize { w: PT, h: PT });
        // Template: the menu bar tints it for light/dark.
        let _: () = msg1(img.ptr(), objc_sel(c"setTemplate:"), 1i8);
        let _: () = msg1(b, objc_sel(c"setImage:"), img.ptr());
    }
}

/// Fill the menu from the model (it is about to open).
unsafe fn rebuild(st: &State) {
    unsafe {
        let menu = st.menu.ptr();
        let _: () = msg0(menu, objc_sel(c"removeAllItems"));
        for (i, it) in tray::MENU.iter().enumerate() {
            if *it == Item::Separator {
                let sep: *mut c_void = msg0(objc_cls(c"NSMenuItem"), objc_sel(c"separatorItem"));
                let _: () = msg1(menu, objc_sel(c"addItem:"), sep);
                continue;
            }
            let mi: *mut c_void = msg0(objc_cls(c"NSMenuItem"), objc_sel(c"alloc"));
            let action = if *it == Item::Status { 0usize } else { objc_sel(c"act:") };
            let mi: *mut c_void =
                msg3(mi, objc_sel(c"initWithTitle:action:keyEquivalent:"), ns_string(&it.label()), action, ns_string(""));
            let Some(mi) = Id::owned(mi) else { continue };
            if *it == Item::Status {
                let _: () = msg1(mi.ptr(), objc_sel(c"setEnabled:"), 0i8);
            } else {
                let _: () = msg1(mi.ptr(), objc_sel(c"setTarget:"), st.target.ptr());
            }
            let _: () = msg1(mi.ptr(), objc_sel(c"setTag:"), i as isize);
            let _: () = msg1(menu, objc_sel(c"addItem:"), mi.ptr());
        }
    }
}

unsafe extern "C" fn needs_update(_this: *mut c_void, _cmd: usize, _menu: *mut c_void) {
    STATE.with(|s| {
        if let Some(st) = s.borrow().as_ref() {
            unsafe { rebuild(st) }
        }
    });
}

unsafe extern "C" fn act(_this: *mut c_void, _cmd: usize, sender: *mut c_void) {
    if sender.is_null() {
        return;
    }
    let tag: isize = unsafe { msg0(sender, objc_sel(c"tag")) };
    if let Some(Item::Do(a)) = tray::MENU.get(tag as usize) {
        tray::push(*a);
    }
}
