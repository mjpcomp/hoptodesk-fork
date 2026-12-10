use super::ffi::*;
use super::Display;
use hbb_common::libc;
use std::{io, ptr, slice};

pub struct Capturer {
    display: Display,
    shmid: i32,
    xcbid: u32,
    buffer: *const u8,

    size: usize,
    saved_raw_data: Vec<u8>, // for faster compare and copy
}

impl Capturer {
    pub fn new(display: Display) -> io::Result<Capturer> {
        // Calculate dimensions.

        let pixel_width = display.pixfmt().bytes_per_pixel();
        let rect = display.rect();
        let size = (rect.w as usize) * (rect.h as usize) * pixel_width;

        // Create a shared memory segment.

        let x_server_user = x_server_user(display.server().raw());
        let mode = if x_server_user.is_some() { 0o600 } else { 0o777 };
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | mode) };

        if shmid == -1 {
            return Err(io::Error::last_os_error());
        }

        if let Some(uid) = x_server_user {
            if let Err(err) = give_segment_to(shmid, uid) {
                unsafe { libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut()) };
                return Err(err);
            }
        }

        // Attach the segment to a readable address.

        let buffer = unsafe { libc::shmat(shmid, ptr::null(), libc::SHM_RDONLY) } as *mut u8;

        if buffer as isize == -1 {
            return Err(io::Error::last_os_error());
        }

        // Attach the segment to XCB.

        let server = display.server().raw();
        let xcbid = unsafe { xcb_generate_id(server) };
        unsafe {
            xcb_shm_attach(
                server,
                xcbid,
                shmid as u32,
                0, // False, i.e. not read-only.
            );
        }

        let c = Capturer {
            display,
            shmid,
            xcbid,
            buffer,
            size,
            saved_raw_data: Vec::new(),
        };
        Ok(c)
    }

    pub fn display(&self) -> &Display {
        &self.display
    }

    fn get_image(&self) {
        let rect = self.display.rect();
        unsafe {
            let request = xcb_shm_get_image_unchecked(
                self.display.server().raw(),
                self.display.root(),
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                !0,
                XCB_IMAGE_FORMAT_Z_PIXMAP,
                self.xcbid,
                0,
            );
            let response =
                xcb_shm_get_image_reply(self.display.server().raw(), request, ptr::null_mut());
            libc::free(response as *mut _);
        }
    }

    pub fn frame<'b>(&'b mut self) -> std::io::Result<&'b [u8]> {
        self.get_image();
        let result = unsafe { slice::from_raw_parts(self.buffer, self.size) };
        crate::would_block_if_equal(&mut self.saved_raw_data, result)?;
        Ok(result)
    }
}

#[cfg(target_os = "linux")]
fn x_server_user(server: *mut xcb_connection_t) -> Option<libc::uid_t> {
    let socket = unsafe { xcb_get_file_descriptor(server) };
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let read = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut peer as *mut libc::ucred as *mut libc::c_void,
            &mut length,
        )
    };
    (read == 0 && peer.pid > 0).then_some(peer.uid)
}

#[cfg(not(target_os = "linux"))]
fn x_server_user(_server: *mut xcb_connection_t) -> Option<libc::uid_t> {
    None
}

fn give_segment_to(shmid: i32, uid: libc::uid_t) -> io::Result<()> {
    if uid == 0 || uid == unsafe { libc::geteuid() } {
        return Ok(());
    }
    let mut segment: libc::shmid_ds = unsafe { std::mem::zeroed() };
    if unsafe { libc::shmctl(shmid, libc::IPC_STAT, &mut segment) } == -1 {
        return Err(io::Error::last_os_error());
    }
    segment.shm_perm.uid = uid;
    if unsafe { libc::shmctl(shmid, libc::IPC_SET, &mut segment) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Drop for Capturer {
    fn drop(&mut self) {
        unsafe {
            // Detach segment from XCB.
            xcb_shm_detach(self.display.server().raw(), self.xcbid);
            // Detach segment from our space.
            libc::shmdt(self.buffer as *mut _);
            // Destroy the shared memory segment.
            libc::shmctl(self.shmid, libc::IPC_RMID, ptr::null_mut());
        }
    }
}
