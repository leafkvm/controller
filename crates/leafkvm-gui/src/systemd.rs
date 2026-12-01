// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only access to PID 1 before the system bus is available.
//!
//! systemd's private peer uses a well-known Sender, which zbus rejects as an
//! invalid unique name. Use sd-bus directly and keep all native objects local
//! to the monitor thread. No callbacks or borrowed native data escape here.

use std::ffi::{c_char, c_int, CStr, CString};
use std::{io, ptr};

const DESTINATION: &CStr = c"org.freedesktop.systemd1";
const MANAGER_PATH: &CStr = c"/org/freedesktop/systemd1";
const MANAGER_INTERFACE: &CStr = c"org.freedesktop.systemd1.Manager";

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unnecessary_transmutes
)]
mod ffi {
    include!(concat!(env!("OUT_DIR"), "/systemd.rs"));
}
use ffi::*;

fn check(result: c_int) -> io::Result<c_int> {
    if result < 0 {
        Err(io::Error::from_raw_os_error(-result))
    } else {
        Ok(result)
    }
}

// Both RAII guards accept null so output arguments are owned even on failure.
// Raw pointers keep these guards !Send and !Sync; a connection never leaves
// the thread that created it. sd-bus copies strings passed to its methods.
pub struct Connection(*mut sd_bus);
struct Message(*mut sd_bus_message);

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe {
            sd_bus_flush_close_unref(self.0);
        }
    }
}

impl Drop for Message {
    fn drop(&mut self) {
        unsafe {
            sd_bus_message_unref(self.0);
        }
    }
}

pub struct Unit {
    pub name: String,
    pub active: String,
    pub path: CString,
}

impl Connection {
    pub fn new() -> io::Result<Self> {
        let mut bus = Self(ptr::null_mut());
        unsafe {
            check(sd_bus_new(&mut bus.0))?;
            check(sd_bus_set_address(
                bus.0,
                c"unix:path=/run/systemd/private".as_ptr(),
            ))?;
            check(sd_bus_set_method_call_timeout(bus.0, 2_000_000))?;
            // sd_bus_new defaults to a peer connection (no Hello to a broker).
            check(sd_bus_start(bus.0))?;
        }
        Ok(bus)
    }

    fn property(&self, path: &CStr, interface: &CStr, member: &CStr) -> io::Result<String> {
        let mut value = ptr::null_mut();
        unsafe {
            check(sd_bus_get_property_string(
                self.0,
                DESTINATION.as_ptr(),
                path.as_ptr(),
                interface.as_ptr(),
                member.as_ptr(),
                ptr::null_mut(),
                &mut value,
            ))?;
            // sd_bus_get_property_string returns an allocated NUL-terminated
            // string on success. Copy it before releasing the allocation.
            let text = CStr::from_ptr(value).to_string_lossy().into_owned();
            libc::free(value.cast());
            Ok(text)
        }
    }

    /// systemd sends every signal (UnitNew/UnitRemoved, PropertiesChanged,
    /// ...) unconditionally to each peer on its private socket. We never
    /// dispatch, so sd_bus_call() parks them in the read queue for the life
    /// of the connection: ~60 kB per leafkvm-server restart, 85 MB in 11 h
    /// of debugging (ssh sessions add more). Dispatching drops them, as no
    /// filter or match is installed.
    pub fn discard_signals(&self) -> io::Result<()> {
        while check(unsafe { sd_bus_process(self.0, ptr::null_mut()) })? > 0 {}
        Ok(())
    }

    pub fn manager_state(&self) -> io::Result<String> {
        self.property(MANAGER_PATH, MANAGER_INTERFACE, c"SystemState")
    }

    pub fn service_status(&self, path: &CStr) -> io::Result<String> {
        self.property(path, c"org.freedesktop.systemd1.Service", c"StatusText")
    }

    pub fn units(&self, names: &[&str]) -> io::Result<Vec<Unit>> {
        let names: Vec<_> = names
            .iter()
            .map(|name| CString::new(*name))
            .collect::<Result<_, _>>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut pointers: Vec<_> = names.iter().map(|name| name.as_ptr().cast_mut()).collect();
        pointers.push(ptr::null_mut());
        let mut call = Message(ptr::null_mut());
        let mut reply = Message(ptr::null_mut());
        unsafe {
            check(sd_bus_message_new_method_call(
                self.0,
                &mut call.0,
                DESTINATION.as_ptr(),
                MANAGER_PATH.as_ptr(),
                MANAGER_INTERFACE.as_ptr(),
                c"ListUnitsByNames".as_ptr(),
            ))?;
            check(sd_bus_message_append_strv(call.0, pointers.as_mut_ptr()))?;
            check(sd_bus_call(
                self.0,
                call.0,
                0,
                ptr::null_mut(),
                &mut reply.0,
            ))?;
            check(sd_bus_message_enter_container(
                reply.0,
                b'a' as c_char,
                c"(ssssssouso)".as_ptr(),
            ))?;
            let mut units = Vec::new();
            while check(sd_bus_message_enter_container(
                reply.0,
                b'r' as c_char,
                c"ssssssouso".as_ptr(),
            ))? > 0
            {
                let name = reply.string(b's')?.to_string_lossy().into_owned();
                check(sd_bus_message_skip(reply.0, c"ss".as_ptr()))?;
                let active = reply.string(b's')?.to_string_lossy().into_owned();
                check(sd_bus_message_skip(reply.0, c"ss".as_ptr()))?;
                let path = reply.string(b'o')?.to_owned();
                check(sd_bus_message_skip(reply.0, c"uso".as_ptr()))?;
                check(sd_bus_message_exit_container(reply.0))?;
                units.push(Unit { name, active, path });
            }
            check(sd_bus_message_exit_container(reply.0))?;
            Ok(units)
        }
    }
}

impl Message {
    fn string(&self, kind: u8) -> io::Result<&CStr> {
        let mut value: *const c_char = ptr::null();
        unsafe {
            let result = check(sd_bus_message_read_basic(
                self.0,
                kind as c_char,
                (&mut value as *mut *const c_char).cast(),
            ))?;
            if result == 0 || value.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Missing systemd reply field",
                ));
            }
            // sd-bus string storage lives as long as this message. All callers
            // copy fields before dropping the message or querying again.
            Ok(CStr::from_ptr(value))
        }
    }
}
