//! Password check through PAM, as GDM and swaylock do it.
//!
//! libpam is loaded at runtime (`dlopen("libpam.so.0")`), so building lnome needs no PAM
//! headers (Debian's `libpam0g-dev` isn't installed here). The PAM service is `lnome-lock` if
//! `/etc/pam.d/lnome-lock` exists, else `swaylock`, else `login`: all three end up in
//! `common-auth` (pam_unix, which checks the password through the setuid `unix_chkpwd` helper,
//! so no special permissions are needed).
//!
//! Slow on failure (pam_unix waits ~2 s): call it off the main thread.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_REFRESH_CRED: c_int = 0x10;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConvFn = unsafe extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int;

#[repr(C)]
struct PamConv {
    conv: ConvFn,
    appdata_ptr: *mut c_void,
}

type PamStart = unsafe extern "C" fn(*const c_char, *const c_char, *const PamConv, *mut *mut c_void) -> c_int;
type PamCall = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type PamStrerror = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;

/// Answers every prompt with the password (pam_unix asks once).
unsafe extern "C" fn conv(
    n: c_int,
    msgs: *mut *const PamMessage,
    out: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int {
    if n <= 0 || msgs.is_null() || out.is_null() {
        return PAM_CONV_ERR;
    }
    let resps = libc::calloc(n as usize, size_of::<PamResponse>()) as *mut PamResponse;
    if resps.is_null() {
        return PAM_BUF_ERR;
    }
    let password = data as *const c_char;
    for i in 0..n as usize {
        let m = *msgs.add(i);
        if m.is_null() {
            continue;
        }
        if matches!((*m).msg_style, PAM_PROMPT_ECHO_OFF | PAM_PROMPT_ECHO_ON) {
            // PAM frees (and pam_unix wipes) the copy.
            (*resps.add(i)).resp = libc::strdup(password);
        }
    }
    *out = resps;
    PAM_SUCCESS
}

pub fn service() -> &'static str {
    ["lnome-lock", "swaylock"]
        .into_iter()
        .find(|s| Path::new("/etc/pam.d").join(s).exists())
        .unwrap_or("login")
}

/// Login name of the current user.
pub fn user_name() -> Option<String> {
    passwd_field(|pw| pw.pw_name)
}

/// The "Full Name" part of the GECOS field, if set.
pub fn full_name() -> Option<String> {
    passwd_field(|pw| pw.pw_gecos)
        .and_then(|g| g.split(',').next().map(str::trim).map(str::to_owned))
        .filter(|g| !g.is_empty())
}

fn passwd_field(f: impl Fn(&libc::passwd) -> *mut c_char) -> Option<String> {
    // SAFETY: getpwuid_r with a buffer we own; strings are copied out before it goes away.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as c_char; 16384];
        let mut res = std::ptr::null_mut();
        libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut res);
        if res.is_null() {
            return None;
        }
        let p = f(&pw);
        (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}

/// Checks `password` for the current user. `Err` carries PAM's message for the log.
/// The password bytes are wiped before returning.
pub fn authenticate(mut password: Vec<u8>) -> Result<(), String> {
    let result = authenticate_inner(&password);
    password.fill(0);
    result
}

fn authenticate_inner(password: &[u8]) -> Result<(), String> {
    let user = user_name().ok_or("unknown user")?;
    if password.contains(&0) {
        return Err("password contains a NUL byte".into());
    }
    // SAFETY: dlopen/dlsym with the signatures from <security/pam_appl.h>; every pointer handed
    // to PAM outlives the PAM handle (pam_end is called before they drop).
    unsafe {
        let lib = libc::dlopen(c"libpam.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return Err("cannot load libpam.so.0".into());
        }
        let sym = |name: &CStr| libc::dlsym(lib, name.as_ptr());
        let (start, auth, setcred, end, strerror) = (
            sym(c"pam_start"),
            sym(c"pam_authenticate"),
            sym(c"pam_setcred"),
            sym(c"pam_end"),
            sym(c"pam_strerror"),
        );
        if [start, auth, setcred, end, strerror].iter().any(|p| p.is_null()) {
            return Err("libpam is missing functions".into());
        }
        let start: PamStart = std::mem::transmute(start);
        let auth: PamCall = std::mem::transmute(auth);
        let setcred: PamCall = std::mem::transmute(setcred);
        let end: PamCall = std::mem::transmute(end);
        let strerror: PamStrerror = std::mem::transmute(strerror);

        let mut pw = password.to_vec();
        pw.push(0);
        let service = CString::new(service()).unwrap();
        let user = CString::new(user).map_err(|_| "bad user name")?;
        let conversation = PamConv {
            conv,
            appdata_ptr: pw.as_ptr() as *mut c_void,
        };
        let mut handle = std::ptr::null_mut();
        let rc = start(service.as_ptr(), user.as_ptr(), &conversation, &mut handle);
        if rc != PAM_SUCCESS {
            pw.fill(0);
            return Err(format!("pam_start failed ({rc})"));
        }
        let rc = auth(handle, 0);
        let msg = CStr::from_ptr(strerror(handle, rc)).to_string_lossy().into_owned();
        if rc == PAM_SUCCESS {
            setcred(handle, PAM_REFRESH_CRED); // e.g. renew Kerberos tickets; failure is harmless
        }
        end(handle, rc);
        pw.fill(0);
        if rc == PAM_SUCCESS {
            Ok(())
        } else {
            Err(msg)
        }
    }
}
