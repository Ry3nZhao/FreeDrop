//! Every Win32 call the service makes, each wrapped in a safe function.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::net::Ipv6Addr;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Properties::{
    DEVPKEY_Device_DriverInfPath, DEVPKEY_Device_DriverProvider, DEVPROPTYPE,
};
use windows_sys::Win32::Foundation::{
    DEVPROPKEY, ERROR_NO_MORE_ITEMS, HLOCAL, LocalFree, NO_ERROR,
};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET6, IpDadStatePreferred, RouterDiscoveryDisabled, SOCKADDR_INET,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::core::BOOL;

use crate::catalog::Device;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn check(ok: BOOL) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A device information set, destroyed on drop.
struct DevInfo(HDEVINFO);

impl Drop for DevInfo {
    fn drop(&mut self) {
        // SAFETY: the set came from SetupDiGetClassDevsW or
        // SetupDiCreateDeviceInfoList and is destroyed once.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn new_devinfo_data() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..unsafe { std::mem::zeroed() }
    }
}

impl DevInfo {
    fn present() -> io::Result<DevInfo> {
        // SAFETY: no class, no enumerator: every present device.
        let set = unsafe {
            SetupDiGetClassDevsW(null(), null(), null_mut(), DIGCF_ALLCLASSES | DIGCF_PRESENT)
        };
        if set == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(DevInfo(set))
    }

    /// A set holding just the device with this instance ID.
    fn open(instance_id: &str) -> io::Result<(DevInfo, SP_DEVINFO_DATA)> {
        // SAFETY: an empty set of no class.
        let set = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
        if set == -1 {
            return Err(io::Error::last_os_error());
        }
        let set = DevInfo(set);
        let mut data = new_devinfo_data();
        let id = wide(instance_id);
        // SAFETY: id is NUL-terminated; data is sized.
        check(unsafe { SetupDiOpenDeviceInfoW(set.0, id.as_ptr(), null_mut(), 0, &mut data) })?;
        Ok((set, data))
    }

    fn instance_id(&self, data: &SP_DEVINFO_DATA) -> io::Result<String> {
        let mut buf = vec![0u16; 512];
        let mut needed = 0;
        // SAFETY: buf holds buf.len() UTF-16 units.
        check(unsafe {
            SetupDiGetDeviceInstanceIdW(
                self.0,
                data,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut needed,
            )
        })?;
        Ok(from_wide(&buf))
    }

    fn registry_strings(&self, data: &SP_DEVINFO_DATA, property: u32) -> Vec<String> {
        let mut buf = vec![0u16; 1024];
        let mut kind = 0;
        let mut needed = 0;
        // SAFETY: the size passed is buf's in bytes.
        let ok = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                self.0,
                data,
                property,
                &mut kind,
                buf.as_mut_ptr().cast(),
                (buf.len() * 2) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        multi_sz(&buf[..(needed as usize / 2).min(buf.len())])
    }

    fn string_property(&self, data: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<String> {
        let mut buf = vec![0u16; 512];
        let mut kind: DEVPROPTYPE = 0;
        let mut needed = 0;
        // SAFETY: the size passed is buf's in bytes.
        let ok = unsafe {
            SetupDiGetDevicePropertyW(
                self.0,
                data,
                key,
                &mut kind,
                buf.as_mut_ptr().cast(),
                (buf.len() * 2) as u32,
                &mut needed,
                0,
            )
        };
        (ok != 0).then(|| from_wide(&buf))
    }
}

/// PCI and USB devices present, with their hardware IDs. Reads only.
pub fn devices() -> io::Result<Vec<Device>> {
    let set = DevInfo::present()?;
    let mut out = Vec::new();
    for index in 0.. {
        let mut data = new_devinfo_data();
        // SAFETY: data is sized; the set is valid.
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                break;
            }
            return Err(err);
        }
        let Ok(instance_id) = set.instance_id(&data) else {
            continue;
        };
        let upper = instance_id.to_ascii_uppercase();
        if !upper.starts_with("PCI\\") && !upper.starts_with("USB\\") {
            continue;
        }
        out.push(Device {
            hardware_ids: set.registry_strings(&data, SPDRP_HARDWAREID),
            instance_id,
        });
    }
    Ok(out)
}

/// The driver a device runs now: its provider and the INF it came from
/// (`oem12.inf`, or an inbox one such as `netwtw10.inf`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Driver {
    pub provider: Option<String>,
    pub inf: Option<String>,
}

pub fn driver(instance_id: &str) -> io::Result<Driver> {
    let (set, data) = DevInfo::open(instance_id)?;
    Ok(Driver {
        provider: set.string_property(&data, &DEVPKEY_Device_DriverProvider),
        inf: set.string_property(&data, &DEVPKEY_Device_DriverInfPath),
    })
}

/// Binds every present device with `hardware_id` to the driver in `inf`,
/// even if Windows ranks another better. Returns whether a reboot is
/// needed.
pub fn bind(hardware_id: &str, inf: &str) -> io::Result<bool> {
    let id = wide(hardware_id);
    let inf = wide(inf);
    let mut reboot: BOOL = 0;
    // SAFETY: both strings are NUL-terminated.
    check(unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            null_mut(),
            id.as_ptr(),
            inf.as_ptr(),
            INSTALLFLAG_FORCE,
            &mut reboot,
        )
    })?;
    Ok(reboot != 0)
}

/// Removes the device node (not its driver packages) and asks Windows to
/// find it again, which installs the best-ranked driver: the vendor's.
pub fn reinstall(instance_id: &str) -> io::Result<()> {
    let (set, data) = DevInfo::open(instance_id)?;
    let mut reboot: BOOL = 0;
    // SAFETY: data belongs to set.
    check(unsafe { DiUninstallDevice(null_mut(), set.0, &data, 0, &mut reboot) })?;
    drop(set);
    rescan()
}

pub fn rescan() -> io::Result<()> {
    let mut root = 0;
    // SAFETY: a null device ID locates the root.
    let cr = unsafe { CM_Locate_DevNodeW(&mut root, null(), CM_LOCATE_DEVNODE_NORMAL) };
    if cr != CR_SUCCESS {
        return Err(io::Error::other(format!("CM_Locate_DevNode: {cr}")));
    }
    // SAFETY: root is a devnode handle.
    let cr = unsafe { CM_Reenumerate_DevNode(root, CM_REENUMERATE_SYNCHRONOUS) };
    if cr != CR_SUCCESS {
        return Err(io::Error::other(format!("CM_Reenumerate_DevNode: {cr}")));
    }
    Ok(())
}

/// A job object that kills its processes when the last handle to it
/// closes: if the service dies, so does the radio process.
pub struct Job(OwnedHandle);

impl Job {
    pub fn kill_on_close() -> io::Result<Job> {
        // SAFETY: an anonymous job with default security.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle we own.
        let job = Job(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) });
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        // SAFETY: limits has the size passed.
        check(unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })?;
        Ok(job)
    }

    pub fn assign(&self, process: &impl AsRawHandle) -> io::Result<()> {
        // SAFETY: both handles are live.
        check(unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process.as_raw_handle()) })
    }
}

/// Security attributes from an SDDL string, for the control pipe.
pub struct Security {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

// The descriptor is immutable once made.
unsafe impl Send for Security {}
unsafe impl Sync for Security {}

impl Security {
    pub fn from_sddl(sddl: &str) -> io::Result<Security> {
        let text = wide(sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: text is NUL-terminated; the descriptor is freed on drop.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Security {
            descriptor,
            attributes: SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            },
        })
    }

    /// Creates a pipe instance with these attributes.
    pub fn create_pipe(
        &self,
        options: &tokio::net::windows::named_pipe::ServerOptions,
        name: &str,
    ) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        // SAFETY: the attributes and their descriptor outlive the call.
        unsafe {
            options.create_with_security_attributes_raw(
                name,
                (&self.attributes as *const SECURITY_ATTRIBUTES)
                    .cast_mut()
                    .cast::<c_void>(),
            )
        }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptor..., freed once.
        unsafe { LocalFree(self.descriptor as HLOCAL) };
    }
}

/// 1 ms timer resolution while the radio runs: AWDL's slots are 16 ms and
/// the default 15.6 ms tick misses them (`docs/AIRDROP.md` section 4.4).
pub struct TimerResolution;

impl TimerResolution {
    pub fn fine() -> TimerResolution {
        // SAFETY: paired with timeEndPeriod in drop.
        unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) };
        TimerResolution
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        // SAFETY: undoes the timeBeginPeriod above.
        unsafe { windows_sys::Win32::Media::timeEndPeriod(1) };
    }
}

/// Gives the interface with index `index` exactly one IPv6 address,
/// `addr` (link-local): removes the one Windows made up, so the source
/// address of every packet maps to the AWDL MAC address. Also turns off
/// duplicate address detection and router discovery there, which have no
/// one to talk to on AWDL.
pub fn set_link_local(index: u32, addr: Ipv6Addr) -> io::Result<()> {
    let mut row: MIB_IPINTERFACE_ROW = unsafe { std::mem::zeroed() };
    // SAFETY: row is a valid out-parameter.
    unsafe { InitializeIpInterfaceEntry(&mut row) };
    row.Family = AF_INET6;
    row.InterfaceIndex = index;
    // SAFETY: as above.
    win32(unsafe { GetIpInterfaceEntry(&mut row) })?;
    row.DadTransmits = 0;
    row.RouterDiscoveryBehavior = RouterDiscoveryDisabled;
    row.ManagedAddressConfigurationSupported = false;
    row.OtherStatefulConfigurationSupported = false;
    row.SitePrefixLength = 0;
    // SAFETY: as above.
    win32(unsafe { SetIpInterfaceEntry(&mut row) })?;

    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = null_mut();
    // SAFETY: freed with FreeMibTable below.
    win32(unsafe { GetUnicastIpAddressTable(AF_INET6, &mut table) })?;
    let rows = unsafe {
        std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    for existing in rows {
        if existing.InterfaceIndex != index {
            continue;
        }
        // SAFETY: an AF_INET6 table holds IPv6 addresses.
        let octets = unsafe { existing.Address.Ipv6.sin6_addr.u.Byte };
        if Ipv6Addr::from(octets) != addr {
            // SAFETY: the row came from the table.
            unsafe { DeleteUnicastIpAddressEntry(existing) };
        }
    }
    // SAFETY: allocated by GetUnicastIpAddressTable.
    unsafe { FreeMibTable(table.cast()) };

    let mut row: MIB_UNICASTIPADDRESS_ROW = unsafe { std::mem::zeroed() };
    // SAFETY: row is a valid out-parameter.
    unsafe { InitializeUnicastIpAddressEntry(&mut row) };
    row.InterfaceIndex = index;
    let mut address: SOCKADDR_INET = unsafe { std::mem::zeroed() };
    address.Ipv6.sin6_family = AF_INET6;
    address.Ipv6.sin6_addr.u.Byte = addr.octets();
    row.Address = address;
    row.OnLinkPrefixLength = 64;
    row.DadState = IpDadStatePreferred;
    // SAFETY: a filled-in row.
    match unsafe { CreateUnicastIpAddressEntry(&row) } {
        NO_ERROR => Ok(()),
        // ERROR_OBJECT_ALREADY_EXISTS
        5010 => Ok(()),
        err => Err(io::Error::from_raw_os_error(err as i32)),
    }
}

fn win32(err: u32) -> io::Result<()> {
    if err == NO_ERROR {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(err as i32))
    }
}

/// Loads Wintun from beside the service, never from the search path.
pub fn load_wintun(path: &std::path::Path) -> io::Result<wintun::Wintun> {
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not installed", path.display()),
        ));
    }
    // SAFETY: wintun.dll is WireGuard's signed library, installed by
    // FreeDrop's installer into the service's own (admin-only) folder.
    unsafe { wintun::load_from_path(path) }.map_err(io::Error::other)
}

/// The process serving the other end of a pipe.
pub fn pipe_server_pid(pipe: &impl AsRawHandle) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: a live pipe handle.
    check(unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
            pipe.as_raw_handle(),
            &mut pid,
        )
    })?;
    Ok(pid)
}
