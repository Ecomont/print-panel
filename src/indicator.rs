use glib::object::ObjectType;
use std::{
    ffi::{CString, c_char, c_int, c_void},
    path::Path,
    ptr::NonNull,
};

#[link(
    name = "libayatana-appindicator3.so.1",
    kind = "dylib",
    modifiers = "+verbatim"
)]
unsafe extern "C" {
    fn app_indicator_new(id: *const c_char, icon: *const c_char, category: c_int) -> *mut c_void;
    fn app_indicator_set_status(indicator: *mut c_void, status: c_int);
    fn app_indicator_set_title(indicator: *mut c_void, title: *const c_char);
    fn app_indicator_set_icon_full(
        indicator: *mut c_void,
        icon: *const c_char,
        description: *const c_char,
    );
    fn app_indicator_set_label(indicator: *mut c_void, label: *const c_char, guide: *const c_char);
    fn app_indicator_set_menu(indicator: *mut c_void, menu: *mut gtk::ffi::GtkMenu);
}

pub struct Indicator(NonNull<c_void>);

fn cstring(value: &str) -> CString {
    CString::new(value.replace('\0', "")).expect("NUL removed")
}

impl Indicator {
    pub fn new(demo: bool) -> anyhow::Result<Self> {
        let id = if demo {
            c"print-panel-demo"
        } else {
            c"print-panel"
        };
        let title = if demo {
            c"Print Panel · Demo"
        } else {
            c"Print Panel"
        };
        // AppIndicator owns a reference to its menu. All calls run on the GTK main thread.
        let indicator = NonNull::new(unsafe {
            app_indicator_new(id.as_ptr(), c"printer-symbolic".as_ptr(), 3)
        })
        .ok_or_else(|| anyhow::anyhow!("No se pudo crear el indicador."))?;
        unsafe {
            app_indicator_set_title(indicator.as_ptr(), title.as_ptr());
            app_indicator_set_status(indicator.as_ptr(), 1);
        }
        Ok(Self(indicator))
    }

    pub fn draw(&self, path: &Path, text: &str, accessible: &str) {
        let icon = cstring(&path.to_string_lossy());
        let accessible = cstring(accessible);
        let text = cstring(text);
        unsafe {
            app_indicator_set_icon_full(self.0.as_ptr(), icon.as_ptr(), accessible.as_ptr());
            app_indicator_set_label(self.0.as_ptr(), text.as_ptr(), text.as_ptr());
        }
    }

    pub fn menu(&self, menu: &gtk::Menu) {
        unsafe { app_indicator_set_menu(self.0.as_ptr(), menu.as_ptr()) };
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        unsafe {
            app_indicator_set_status(self.0.as_ptr(), 0);
            glib::gobject_ffi::g_object_unref(self.0.as_ptr().cast());
        }
    }
}
