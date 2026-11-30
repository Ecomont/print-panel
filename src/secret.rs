use anyhow::{Result, bail};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::null_mut,
};

type GlibError = glib::ffi::GError;

#[link(name = "libsecret-1.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn secret_schema_new(name: *const c_char, flags: c_int, ...) -> *mut c_void;
    fn secret_schema_unref(schema: *mut c_void);
    fn secret_password_lookup_sync(
        schema: *mut c_void,
        cancellable: *mut c_void,
        error: *mut *mut GlibError,
        ...
    ) -> *mut c_char;
    fn secret_password_store_sync(
        schema: *mut c_void,
        collection: *const c_char,
        label: *const c_char,
        password: *const c_char,
        cancellable: *mut c_void,
        error: *mut *mut GlibError,
        ...
    ) -> c_int;
    fn secret_password_clear_sync(
        schema: *mut c_void,
        cancellable: *mut c_void,
        error: *mut *mut GlibError,
        ...
    ) -> c_int;
    fn secret_password_free(password: *mut c_char);
}

struct Schema(*mut c_void);
impl Schema {
    fn new() -> Self {
        // Keep the existing schema and attribute so migrated profiles reuse their keyring entries.
        Self(unsafe {
            secret_schema_new(
                c"org.printpanel.Printer".as_ptr(),
                0,
                c"printer".as_ptr(),
                0_i32,
                std::ptr::null::<c_char>(),
            )
        })
    }
}
impl Drop for Schema {
    fn drop(&mut self) {
        unsafe { secret_schema_unref(self.0) };
    }
}

fn check_error(error: *mut GlibError) -> Result<()> {
    if !error.is_null() {
        unsafe { glib::ffi::g_error_free(error) };
        bail!("No se pudo acceder al llavero de la sesión.");
    }
    Ok(())
}

pub fn lookup(id: &str) -> Result<String> {
    let schema = Schema::new();
    let id = CString::new(id)?;
    let mut error = null_mut();
    let password = unsafe {
        secret_password_lookup_sync(
            schema.0,
            null_mut(),
            &mut error,
            c"printer".as_ptr(),
            id.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    check_error(error)?;
    if password.is_null() {
        return Ok(String::new());
    }
    let result = unsafe { CStr::from_ptr(password).to_string_lossy().into_owned() };
    unsafe { secret_password_free(password) };
    Ok(result)
}

pub fn store(id: &str, name: &str, password: &str) -> Result<()> {
    let schema = Schema::new();
    let id = CString::new(id)?;
    let label = CString::new(format!("Print Panel · {name}"))?;
    let password = CString::new(password)?;
    let mut error = null_mut();
    let written = unsafe {
        secret_password_store_sync(
            schema.0,
            c"default".as_ptr(),
            label.as_ptr(),
            password.as_ptr(),
            null_mut(),
            &mut error,
            c"printer".as_ptr(),
            id.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    check_error(error)?;
    if written == 0 {
        bail!("El llavero no guardó la credencial.");
    }
    Ok(())
}

pub fn clear(id: &str) -> Result<()> {
    let schema = Schema::new();
    let id = CString::new(id)?;
    let mut error = null_mut();
    unsafe {
        secret_password_clear_sync(
            schema.0,
            null_mut(),
            &mut error,
            c"printer".as_ptr(),
            id.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    check_error(error)
}
