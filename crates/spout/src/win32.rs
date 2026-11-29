//! The sender and receiver: Direct3D 11 and the named Win32 objects.

use std::collections::BTreeSet;
use std::ffi::{CString, c_void};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_FLAG, D3D11_RESOURCE_MISC_SHARED, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::Win32::System::LibraryLoader::GetModuleFileNameA;
use windows::Win32::System::Memory::{
    CreateFileMappingA, FILE_MAP_ALL_ACCESS, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingA, PAGE_READWRITE,
    UnmapViewOfFile, VirtualQuery,
};
use windows::Win32::System::Threading::{CreateMutexA, CreateSemaphoreA, ReleaseMutex, ReleaseSemaphore, WaitForSingleObject};
use windows::core::{Interface, PCSTR};

use crate::{MAX_SENDERS, NAME_LEN, free_name, info_bytes, list_bytes, list_names};

/// How long a lock is waited for: four frames at 60 fps, as Spout does.
const LOCK_MS: u32 = 67;

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn pcstr(s: &CString) -> PCSTR {
    PCSTR(s.as_ptr() as *const u8)
}

/// A handle closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Wait for a mutex; one left by a process that crashed is ours now.
fn lock(mutex: &Handle) -> bool {
    let r = unsafe { WaitForSingleObject(mutex.0, LOCK_MS) };
    r == WAIT_OBJECT_0 || r == WAIT_ABANDONED
}

fn unlock(mutex: &Handle) {
    let _ = unsafe { ReleaseMutex(mutex.0) };
}

/// Named shared memory, mapped, with its `_mutex`.
struct Shared {
    /// Held so the memory lives as long as this does.
    _map: Handle,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    /// What the mapping really holds (an older app may have made it
    /// smaller than asked).
    len: usize,
    mutex: Handle,
}

impl Shared {
    /// Create `name` with `size` bytes, or open it at whatever size it has.
    fn create(name: &str, size: usize) -> windows::core::Result<Shared> {
        let n = cstr(name);
        let map = Handle(unsafe { CreateFileMappingA(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size as u32, pcstr(&n))? });
        Self::mapped(name, map)
    }

    /// Open `name`, which another app made; fails if there is none.
    fn open(name: &str) -> windows::core::Result<Shared> {
        let n = cstr(name);
        let map = Handle(unsafe { OpenFileMappingA(FILE_MAP_ALL_ACCESS.0, false, pcstr(&n))? });
        Self::mapped(name, map)
    }

    fn mapped(name: &str, map: Handle) -> windows::core::Result<Shared> {
        let view = unsafe { MapViewOfFile(map.0, FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        if view.Value.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        unsafe { VirtualQuery(Some(view.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
        let m = cstr(&format!("{name}_mutex"));
        let mutex = Handle(unsafe { CreateMutexA(None, false, pcstr(&m))? });
        Ok(Shared { _map: map, view, len: info.RegionSize, mutex })
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.view.Value as *mut u8, self.len) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // The view first; the mapping's handle closes after.
        let _ = unsafe { UnmapViewOfFile(self.view) };
    }
}

/// Whether a sender called `name` exists: its info block opens.
fn exists(name: &str) -> bool {
    let n = cstr(name);
    match unsafe { OpenFileMappingA(FILE_MAP_ALL_ACCESS.0, false, pcstr(&n)) } {
        Ok(h) => {
            drop(Handle(h));
            true
        }
        Err(_) => false,
    }
}

/// Read, change and write back the sender list, holding its lock; and
/// set the active sender to the name `change` returns. The active name's
/// memory is returned, to keep open as long as it should last.
fn edit_list(change: impl FnOnce(&mut BTreeSet<String>) -> Option<String>) -> Option<Shared> {
    let mut list = Shared::create("SpoutSenderNames", MAX_SENDERS * NAME_LEN).ok()?;
    if !lock(&list.mutex) {
        return None;
    }
    let slots = (list.len / NAME_LEN).min(MAX_SENDERS);
    let mut names = list_names(&list.bytes()[..slots * NAME_LEN]);
    let active = change(&mut names);
    let bytes = list_bytes(&names, slots);
    list.bytes()[..bytes.len()].copy_from_slice(&bytes);
    let mut kept = None;
    if let Some(active) = active
        && let Ok(mut a) = Shared::create("ActiveSenderName", NAME_LEN)
        && lock(&a.mutex)
    {
        let n = a.len.min(NAME_LEN);
        let b = a.bytes();
        b[..n].fill(0);
        let name = active.as_bytes();
        b[..name.len().min(n - 1)].copy_from_slice(&name[..name.len().min(n - 1)]);
        unlock(&a.mutex);
        kept = Some(a);
    }
    unlock(&list.mutex);
    kept
}

/// The shared texture and its handle.
struct Texture {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
}

pub struct Spout {
    name: String,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    info: Shared,
    access: Handle,
    count: Handle,
    texture: Option<Texture>,
    listed: bool,
    /// The active sender's name, held open while we set it.
    active: Option<Shared>,
}

impl Spout {
    /// A sender called `name` (or `name_1` and on, when taken).
    pub fn start(name: &str) -> windows::core::Result<Spout> {
        let (device, context) = device()?;
        let name = free_name(name, exists);
        // The info block first, so the name never appears without it.
        let info = Shared::create(&name, 280)?;
        let a = cstr(&format!("{name}_SpoutAccessMutex"));
        let access = Handle(unsafe { CreateMutexA(None, false, pcstr(&a))? });
        let c = cstr(&format!("{name}_Count_Semaphore"));
        let count = Handle(unsafe { CreateSemaphoreA(None, 1, i32::MAX, pcstr(&c))? });
        Ok(Spout { name, device, context, info, access, count, texture: None, listed: false, active: None })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Share a `width` by `height` BGRA picture (rows packed).
    pub fn send(&mut self, width: u32, height: u32, bgra: &[u8]) -> windows::core::Result<()> {
        if width == 0 || height == 0 || bgra.len() < width as usize * height as usize * 4 {
            return Ok(());
        }
        if self.texture.as_ref().is_none_or(|t| (t.width, t.height) != (width, height)) {
            self.make_texture(width, height)?;
        }
        let Some(t) = &self.texture else { return Ok(()) };
        if !lock(&self.access) {
            // A receiver is holding it: skip this frame, as Spout does.
            return Ok(());
        }
        unsafe {
            self.context.UpdateSubresource(&t.texture, 0, None, bgra.as_ptr() as *const c_void, width * 4, 0);
            self.context.Flush();
            // One more frame: down one, up two.
            WaitForSingleObject(self.count.0, 0);
            let _ = ReleaseSemaphore(self.count.0, 2, None);
        }
        unlock(&self.access);
        Ok(())
    }

    fn make_texture(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        self.texture = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.ok_or_else(windows::core::Error::from_thread)?;
        let handle = unsafe { texture.cast::<IDXGIResource>()?.GetSharedHandle()? };
        // Legacy shared handles fit in 32 bits; Spout stores them so.
        let info = info_bytes(handle.0 as usize as u32, width, height, &exe_path());
        if lock(&self.info.mutex) {
            let n = self.info.len.min(280);
            self.info.bytes()[..n].copy_from_slice(&info[..n]);
            unlock(&self.info.mutex);
        }
        self.texture = Some(Texture { texture, width, height });
        if !self.listed {
            let name = self.name.clone();
            self.active = edit_list(|names| {
                names.insert(name.clone());
                Some(name)
            });
            self.listed = true;
        }
        Ok(())
    }
}

impl Drop for Spout {
    fn drop(&mut self) {
        if !self.listed {
            return;
        }
        let name = self.name.clone();
        edit_list(|names| {
            names.remove(&name);
            // Another sender becomes active, as Spout does.
            names.iter().next().cloned()
        });
    }
}

/// A Direct3D 11 device on the default adapter: the GPU if there is one,
/// else Windows' software renderer.
fn device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
    let attempt = |kind: D3D_DRIVER_TYPE| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        unsafe { D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), Some(&levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))? };
        Ok((device.ok_or_else(windows::core::Error::from_thread)?, context.ok_or_else(windows::core::Error::from_thread)?))
    };
    attempt(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| attempt(D3D_DRIVER_TYPE_WARP))
}

fn exe_path() -> String {
    let mut buf = [0u8; 260];
    let n = unsafe { GetModuleFileNameA(None, &mut buf) } as usize;
    String::from_utf8_lossy(&buf[..n.min(buf.len())]).into_owned()
}

/// The senders there are: the names in the sender list whose info block
/// still opens.
pub fn senders() -> Vec<String> {
    let Ok(mut list) = Shared::open("SpoutSenderNames") else { return Vec::new() };
    if !lock(&list.mutex) {
        return Vec::new();
    }
    let slots = (list.len / NAME_LEN).min(MAX_SENDERS);
    let names = list_names(&list.bytes()[..slots * NAME_LEN]);
    unlock(&list.mutex);
    names.into_iter().filter(|n| exists(n)).collect()
}

/// The shared texture as opened here, and a copy the CPU can read.
struct Opened {
    handle: u32,
    /// The size the info block gave when it was opened.
    announced: (u32, u32),
    shared: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
}

/// Receiving one sender's frames.
pub struct Receiver {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    info: Shared,
    access: Handle,
    count: Handle,
    opened: Option<Opened>,
    last_count: i32,
}

impl Receiver {
    /// Connect to the sender called `name`.
    pub fn connect(name: &str) -> windows::core::Result<Receiver> {
        let (device, context) = device()?;
        let info = Shared::open(name)?;
        let a = cstr(&format!("{name}_SpoutAccessMutex"));
        let access = Handle(unsafe { CreateMutexA(None, false, pcstr(&a))? });
        let c = cstr(&format!("{name}_Count_Semaphore"));
        let count = Handle(unsafe { CreateSemaphoreA(None, 1, i32::MAX, pcstr(&c))? });
        Ok(Receiver { device, context, info, access, count, opened: None, last_count: -1 })
    }

    /// The sender's newest frame (BGRA, rows packed), if there is one it has
    /// not given yet.
    pub fn receive(&mut self) -> windows::core::Result<Option<(u32, u32, Vec<u8>)>> {
        // What the sender says it shares now.
        if !lock(&self.info.mutex) {
            return Ok(None);
        }
        let b = self.info.bytes();
        let field = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let (handle, width, height) = (field(0), field(4), field(8));
        unlock(&self.info.mutex);
        if handle == 0 || width == 0 || height == 0 {
            return Ok(None);
        }
        // A new handle or size means a new texture.
        if self.opened.as_ref().is_none_or(|o| o.handle != handle || o.announced != (width, height)) {
            self.open(handle, (width, height))?;
        }
        // A frame counter that has not moved means nothing new (0: the
        // sender does not count, so every frame is new).
        let mut previous = 0i32;
        unsafe {
            WaitForSingleObject(self.count.0, 0);
            let _ = ReleaseSemaphore(self.count.0, 1, Some(&mut previous));
        }
        if previous != 0 && previous == self.last_count {
            return Ok(None);
        }
        self.last_count = previous;
        let Some(o) = &self.opened else { return Ok(None) };
        if !lock(&self.access) {
            return Ok(None);
        }
        unsafe { self.context.CopyResource(&o.staging, &o.shared) };
        unlock(&self.access);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { self.context.Map(&o.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let row = o.width as usize * 4;
        let mut out = vec![0u8; row * o.height as usize];
        for y in 0..o.height as usize {
            let from = unsafe { std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row) };
            out[y * row..(y + 1) * row].copy_from_slice(from);
        }
        unsafe { self.context.Unmap(&o.staging, 0) };
        Ok(Some((o.width, o.height, out)))
    }

    fn open(&mut self, handle: u32, announced: (u32, u32)) -> windows::core::Result<()> {
        self.opened = None;
        // Legacy shared handles are 32 bits, widened as Spout does.
        let h = HANDLE(handle as i32 as isize as *mut c_void);
        let mut shared: Option<ID3D11Texture2D> = None;
        unsafe { self.device.OpenSharedResource(h, &mut shared)? };
        let shared = shared.ok_or_else(windows::core::Error::from_thread)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { shared.GetDesc(&mut desc) };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
        let staging = staging.ok_or_else(windows::core::Error::from_thread)?;
        // The texture's own size counts, if the info block differs.
        self.opened = Some(Opened { handle, announced, shared, staging, width: desc.Width, height: desc.Height });
        self.last_count = -1;
        Ok(())
    }
}
