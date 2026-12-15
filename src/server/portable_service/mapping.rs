use crate::platform::windows::wide_string;
use hbb_common::{anyhow::Context, bail, log, ResultType};
use std::{io, mem::size_of};
use windows::{
    core::{Owned, PCWSTR},
    Win32::{
        Foundation::{
            GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, HLOCAL,
            INVALID_HANDLE_VALUE,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        System::Memory::{
            CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
            FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION,
            MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, PAGE_READWRITE,
        },
    },
};

const ACCESS: FILE_MAP = FILE_MAP(FILE_MAP_READ.0 | FILE_MAP_WRITE.0);

fn mapping_name(owner_pid: u32) -> Vec<u16> {
    let app: String = hbb_common::config::APP_NAME
        .read()
        .unwrap()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    wide_string(&format!(r"Local\{app}.portable_service.{owner_pid}"))
}

pub(super) struct Mapping {
    view: View,
    len: usize,
    _handle: Owned<HANDLE>,
}

impl Mapping {
    pub(super) fn create(len: usize) -> ResultType<Self> {
        if len == 0 || len > isize::MAX as usize {
            bail!("Invalid portable service shared memory size: {len}");
        }
        let name = mapping_name(std::process::id());
        let sid = crate::ipc::current_user_sid_string()?;
        let sddl = wide_string(&format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{sid})S:(ML;;NWNR;;;ME)"
        ));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        let _descriptor = unsafe { Owned::new(HLOCAL(descriptor.0)) };
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let (handle, already_exists) = unsafe {
            SetLastError(ERROR_SUCCESS);
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&attributes),
                PAGE_READWRITE,
                ((len as u64) >> u32::BITS) as u32,
                len as u32,
                PCWSTR(name.as_ptr()),
            )?;
            (Owned::new(handle), GetLastError() == ERROR_ALREADY_EXISTS)
        };
        if already_exists {
            bail!("Portable service shared memory already exists");
        }
        let view = View::map(*handle)?;
        Ok(Self {
            view,
            len,
            _handle: handle,
        })
    }

    pub(super) fn open(owner_pid: u32) -> ResultType<Self> {
        let name = mapping_name(owner_pid);
        let handle =
            unsafe { Owned::new(OpenFileMappingW(ACCESS.0, false, PCWSTR(name.as_ptr()))?) };
        let view = View::map(*handle)?;
        let len = view.writable_len()?;
        Ok(Self {
            view,
            len,
            _handle: handle,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.view.0.Value.cast()
    }
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn map(handle: HANDLE) -> ResultType<Self> {
        let address = unsafe { MapViewOfFile(handle, ACCESS, 0, 0, 0) };
        if address.Value.is_null() {
            return Err(io::Error::last_os_error())
                .context("Failed to map portable service shared memory");
        }
        Ok(Self(address))
    }

    fn writable_len(&self) -> ResultType<usize> {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let written = unsafe {
            VirtualQuery(
                Some(self.0.Value),
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if written == 0 {
            return Err(io::Error::last_os_error())
                .context("Failed to inspect portable service shared memory");
        }
        if info.State != MEM_COMMIT
            || info.Protect != PAGE_READWRITE
            || info.RegionSize > isize::MAX as usize
        {
            bail!("Portable service shared memory is not a writable view");
        }
        Ok(info.RegionSize)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if let Err(err) = unsafe { UnmapViewOfFile(self.0) } {
            log::warn!("Failed to unmap portable service shared memory: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mapping;

    #[test]
    fn opens_the_mapping_its_owner_created_until_the_owner_drops_it() {
        let creator = Mapping::create(64).unwrap();
        let reader = Mapping::open(std::process::id()).unwrap();
        assert!(reader.len() >= creator.len());
        unsafe {
            creator.as_ptr().write(0x5a);
            assert_eq!(reader.as_ptr().read(), 0x5a);
        }
        assert!(Mapping::create(64).is_err());
        drop((creator, reader));
        assert!(Mapping::open(std::process::id()).is_err());
    }
}
