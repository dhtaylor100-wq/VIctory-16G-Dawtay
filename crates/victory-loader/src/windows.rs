//! Loading a prepared image as a real Windows module and binding it.

use std::collections::HashSet;
use std::ffi::{CString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use anyhow::{Context, Result, bail};
use victory_pe::{ImageInfo, ImportSymbol};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

use crate::thunks::{ImportSite, ThunkBlock, UnimplementedPolicy};
use crate::{
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, ImportResolver, PreparedImage, Provenance, Resolution,
    prepare,
};

/// A title image mapped into this process. A clone names the same mapping
/// (no reference of its own): unload one copy only.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    module: HMODULE,
    path: PathBuf,
    info: ImageInfo,
}

// SAFETY: HMODULE is a process-wide handle (the base address); using it from
// any thread is fine.
unsafe impl Send for LoadedImage {}
// SAFETY: as above; `LoadedImage` has no interior mutability.
unsafe impl Sync for LoadedImage {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImport {
    pub dll: String,
    pub symbol: String,
}

/// Outcome of [`LoadedImage::bind_imports`].
#[derive(Debug, Default, Clone)]
pub struct BindReport {
    pub hle: usize,
    pub host: usize,
    pub title: usize,
    pub missing: Vec<MissingImport>,
}

/// Writes the prepared copy into `dir` and maps it with the Windows loader.
///
/// `dir` receives derived game data, so it must be outside the repository.
pub fn load(prepared: &PreparedImage, dir: &Path) -> Result<LoadedImage> {
    victory_core::ensure_outside_repo(dir)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(prepared.file_name());
    write_if_changed(&path, &prepared.bytes)?;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated path. The image has no entry point
    // and no imports, so loading it runs no title code.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if module.is_null() {
        bail!(
            "LoadLibraryExW({}) failed: {}{}",
            path.display(),
            std::io::Error::last_os_error(),
            if prepared.info.has_relocations {
                ""
            } else {
                " (image has no relocations; its preferred base may be taken)"
            }
        );
    }
    let loaded = LoadedImage {
        module,
        path,
        info: prepared.info.clone(),
    };
    // A DLL indexes its TLS properly; only an exe assumes index 0.
    if !loaded.info.is_dll() {
        // SAFETY: just mapped, and no title code has run.
        unsafe { crate::tls::redirect(loaded.base(), &loaded.info) }?;
    }
    tracing::info!(
        base = format_args!("{:#x}", loaded.base()),
        preferred = format_args!("{:#x}", loaded.info.image_base),
        path = %loaded.path.display(),
        "image mapped"
    );
    crate::threads::mapped(&loaded);
    Ok(loaded)
}

/// Maps the DLLs the title ships in `title_dir` that `main` imports,
/// directly or through each other, in initialisation order (dependencies
/// first). Only DLL names `wanted` accepts are considered, so DLLs the host
/// or our runtime provide stay with them. Imports are not bound.
pub fn load_title_dlls(
    main: &ImageInfo,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let dirs = (title_dir, cache_dir);
    map_imports(main, dirs, wanted, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

/// Maps the DLL `name` from `title_dir` like [`load_title_dlls`] does, with
/// the title DLLs it imports (dependencies first, `name` last); empty if
/// `wanted` refuses it or the folder has no such file. For DLLs a title
/// loads itself; `wanted` must refuse those already mapped.
pub fn load_title_dll(
    name: &str,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let dirs = (title_dir, cache_dir);
    map_dll(name, dirs, wanted, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

fn map_imports(
    info: &ImageInfo,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    for module in info.imports.iter().chain(&info.delay_imports) {
        map_dll(&module.dll, dirs, wanted, seen, loaded)?;
    }
    Ok(())
}

fn map_dll(
    name: &str,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    let name = name.to_ascii_lowercase();
    let path = dirs.0.join(&name);
    if !seen.insert(name.clone()) || !wanted(&name) || !path.is_file() {
        return Ok(());
    }
    let original = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let prepared = prepare(&original).with_context(|| format!("preparing {}", path.display()))?;
    let image = load(&prepared, dirs.1).with_context(|| format!("loading {}", path.display()))?;
    map_imports(&image.info, dirs, wanted, seen, loaded)?;
    loaded.push((name, image));
    Ok(())
}

/// Resolves through `inner`, then through the exports of the title's DLLs.
pub struct WithTitleDlls<'a> {
    pub inner: &'a dyn ImportResolver,
    pub dlls: &'a [(String, LoadedImage)],
}

/// `VICTORY_NO_FSR=1`: the title finds no FidelityFX provider. Its upscaler
/// (FSR 4, a machine-learned model) needs pipelines made from precompiled
/// card code that the host cannot make (`DeserializeComputePipelineStateX`,
/// device method 0x218): most of its passes were left out, the last one ran
/// on what they did not make, and everything that moved left a trail. The
/// loader's four calls answer as a loader with no provider does
/// (`FFX_API_RETURN_NO_PROVIDER`), and the context stays null.
const FFX_NO_PROVIDER: u32 = 4;

extern "C" fn ffx_create_none(context: *mut *mut std::ffi::c_void, _desc: *const std::ffi::c_void, _memory: *const std::ffi::c_void) -> u32 {
    if !context.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *context = std::ptr::null_mut() };
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::info!("VICTORY_NO_FSR: a FidelityFX context refused (no provider)"));
    FFX_NO_PROVIDER
}

extern "C" fn ffx_query_none(_context: *mut *mut std::ffi::c_void, _desc: *mut std::ffi::c_void) -> u32 {
    FFX_NO_PROVIDER
}

extern "C" fn ffx_dispatch_none(_context: *mut *mut std::ffi::c_void, _desc: *const std::ffi::c_void) -> u32 {
    FFX_NO_PROVIDER
}

extern "C" fn ffx_destroy_none(_context: *mut *mut std::ffi::c_void, _memory: *const std::ffi::c_void) -> u32 {
    0
}

/// The loader's own four calls, for `VICTORY_FFX_LOG` (create, query,
/// dispatch, destroy).
static FFX_REAL: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];

/// The chain of a FidelityFX description: each header's type, with the
/// first words after the header.
fn ffx_chain(desc: *const std::ffi::c_void) -> String {
    let mut out = String::new();
    let mut at = desc as *const u64;
    for _ in 0..8 {
        if at.is_null() {
            break;
        }
        // SAFETY: a description the title passes: `{type: u64, next: ptr}`.
        let (kind, next, words) = unsafe { (*at, *at.add(1) as *const u64, std::slice::from_raw_parts(at.add(2), 6).to_vec()) };
        out.push_str(&format!("[{kind:#x} {words:x?}] "));
        at = next;
    }
    out
}

type FfxCreate = extern "C" fn(*mut *mut std::ffi::c_void, *const std::ffi::c_void, *const std::ffi::c_void) -> u32;
type FfxQuery = extern "C" fn(*mut *mut std::ffi::c_void, *mut std::ffi::c_void) -> u32;

type FfxDispatch = extern "C" fn(*mut *mut std::ffi::c_void, *const std::ffi::c_void) -> u32;

extern "C" fn ffx_dispatch_log(context: *mut *mut std::ffi::c_void, desc: *const std::ffi::c_void) -> u32 {
    // SAFETY: the loader's export of this signature.
    let real: FfxDispatch = unsafe { std::mem::transmute(FFX_REAL[2].load(std::sync::atomic::Ordering::Relaxed)) };
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 && !desc.is_null() {
        // SAFETY: the title's description; 64 words of it, as words.
        let words = unsafe { std::slice::from_raw_parts(desc as *const u64, 64) };
        tracing::info!(words = format_args!("{words:x?}"), "VICTORY_FFX_LOG: ffxDispatch");
    }
    real(context, desc)
}

/// `ffxQueryDescGetVersions` (`FFX_API_QUERY_DESC_TYPE_GET_VERSIONS`, 4).
#[repr(C)]
struct FfxGetVersions {
    kind: u64,
    next: *mut std::ffi::c_void,
    create_kind: u64,
    device: *mut std::ffi::c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const std::ffi::c_char,
}

/// `ffxOverrideVersion` (`FFX_API_DESC_TYPE_OVERRIDE_VERSION`, 5).
#[repr(C)]
struct FfxOverrideVersion {
    kind: u64,
    next: *const std::ffi::c_void,
    version: u64,
}

/// The upscaler versions the loader offers for an upscale context, by asking
/// it with `device` (the backend description's device, or none).
fn ffx_versions(device: *mut std::ffi::c_void) -> Vec<(u64, String)> {
    // SAFETY: the loader's export of this signature.
    let query: FfxQuery = unsafe { std::mem::transmute(FFX_REAL[1].load(std::sync::atomic::Ordering::Relaxed)) };
    let mut count: u64 = 16;
    let mut ids = [0u64; 16];
    let mut names = [std::ptr::null::<std::ffi::c_char>(); 16];
    let mut q = FfxGetVersions {
        kind: 4,
        next: std::ptr::null_mut(),
        create_kind: 0x10000,
        device,
        count: &mut count,
        ids: ids.as_mut_ptr(),
        names: names.as_mut_ptr(),
    };
    let r = query(std::ptr::null_mut(), (&raw mut q).cast());
    if r != 0 {
        tracing::info!(result = r, ?device, "VICTORY_FFX_LOG: version list refused");
        return Vec::new();
    }
    (0..count.min(16) as usize)
        .map(|i| {
            let name = if names[i].is_null() {
                String::new()
            } else {
                // SAFETY: a name the loader gave.
                unsafe { std::ffi::CStr::from_ptr(names[i]) }.to_string_lossy().into_owned()
            };
            (ids[i], name)
        })
        .collect()
}

extern "C" fn ffx_create_log(context: *mut *mut std::ffi::c_void, desc: *const std::ffi::c_void, memory: *const std::ffi::c_void) -> u32 {
    // SAFETY: the loader's export of this signature.
    let real: FfxCreate = unsafe { std::mem::transmute(FFX_REAL[0].load(std::sync::atomic::Ordering::Relaxed)) };
    let chain = ffx_chain(desc);
    // The backend description's first word, as the device the list asks for;
    // then none.
    let mut device = std::ptr::null_mut();
    let mut at = desc as *const u64;
    for _ in 0..8 {
        if at.is_null() {
            break;
        }
        // SAFETY: the title's description chain.
        unsafe {
            if *at == 0x1000002 {
                device = *at.add(2) as *mut std::ffi::c_void;
            }
            at = *at.add(1) as *const u64;
        }
    }
    let mut versions = ffx_versions(device);
    if versions.is_empty() {
        versions = ffx_versions(std::ptr::null_mut());
    }
    tracing::info!(?versions, "VICTORY_FFX_LOG: upscaler versions offered");
    // `VICTORY_FSR_VERSION=<major>`: the newest version of that major one.
    let want = std::env::var("VICTORY_FSR_VERSION").ok();
    let chosen = want.as_deref().and_then(|major| {
        versions
            .iter()
            .filter(|(_, n)| n.trim_start_matches(|c: char| !c.is_ascii_digit()).starts_with(&format!("{major}.")))
            .max_by_key(|(id, _)| *id)
            .cloned()
    });
    let r = if let Some((id, name)) = chosen {
        // In front of the title's chain, which goes on behind it.
        let first = desc as *mut u64;
        // SAFETY: the title's first header; its `next` is restored after.
        unsafe {
            let next = *first.add(1);
            let over = Box::new(FfxOverrideVersion { kind: 5, next: next as *const std::ffi::c_void, version: id });
            *first.add(1) = Box::into_raw(over) as u64;
            let r = real(context, desc, memory);
            drop(Box::from_raw(*first.add(1) as *mut FfxOverrideVersion));
            *first.add(1) = next;
            tracing::info!(result = r, version = name, "VICTORY_FSR_VERSION: upscaler version chosen");
            r
        }
    } else {
        real(context, desc, memory)
    };
    tracing::info!(result = r, chain, "VICTORY_FFX_LOG: ffxCreateContext");
    r
}

extern "C" fn ffx_query_log(context: *mut *mut std::ffi::c_void, desc: *mut std::ffi::c_void) -> u32 {
    // SAFETY: as above.
    let real: FfxQuery = unsafe { std::mem::transmute(FFX_REAL[1].load(std::sync::atomic::Ordering::Relaxed)) };
    let before = ffx_chain(desc);
    let r = real(context, desc);
    // A version list: `{header, create type, device, *count, *ids, *names}`.
    let mut names = String::new();
    // SAFETY: the description the title passed, as filled in.
    unsafe {
        let w = desc as *const u64;
        if !w.is_null() && *w == 4 {
            let count = *w.add(4) as *const u64;
            let list = *w.add(6) as *const *const std::ffi::c_char;
            if !count.is_null() && !list.is_null() {
                for i in 0..(*count).min(16) as usize {
                    let n = *list.add(i);
                    if !n.is_null() {
                        names.push_str(&std::ffi::CStr::from_ptr(n).to_string_lossy());
                        names.push(' ');
                    }
                }
            }
        }
    }
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
        tracing::info!(result = r, before, names, "VICTORY_FFX_LOG: ffxQuery");
    }
    r
}

/// Our own upscale in place of the title's FidelityFX one
/// (`VICTORY_UPSCALE`, on unless `0`): FSR 4's passes need pipelines the host
/// cannot make (see `VICTORY_NO_FSR`), and what they left made trails behind
/// everything that moved. The provider's other calls stay its own (they tell
/// the title its jitter); each upscale dispatch is a resampling of the colour
/// into the output, recorded on the title's list by the GPU side.
fn our_upscale() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_UPSCALE").map_or(true, |v| v.trim() != "0"))
}

/// The GPU side's upscale: `(list, output, colour, motion vectors, jitter x, jitter y, motion vector scale x, y, render width, render height)`.
type Upscale = extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void, f32, f32, f32, f32, u32, u32) -> bool;
static FFX_UPSCALE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Set by the runtime: the function that records [`our_upscale`]'s resampling.
pub fn set_ffx_upscale(f: usize) {
    FFX_UPSCALE.store(f, std::sync::atomic::Ordering::Relaxed);
}

/// `FFX_API_DISPATCH_DESC_TYPE_UPSCALE`.
const FFX_DISPATCH_UPSCALE: u64 = 0x1_0001;

extern "C" fn ffx_dispatch_ours(context: *mut *mut std::ffi::c_void, desc: *const std::ffi::c_void) -> u32 {
    let f = FFX_UPSCALE.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 && !desc.is_null() {
        // SAFETY: the title's description: header (type, next), the list,
        // seven resources of six words (colour first, output last), then
        // jitter, motion vector scale, render size, upscale size.
        let w = unsafe { std::slice::from_raw_parts(desc as *const u64, 49) };
        if w[0] == FFX_DISPATCH_UPSCALE {
            // SAFETY: the signature `set_ffx_upscale` was given.
            let up: Upscale = unsafe { std::mem::transmute(f) };
            let (jx, jy) = (f32::from_bits(w[45] as u32), f32::from_bits((w[45] >> 32) as u32));
            let (rw, rh) = (w[47] as u32, (w[47] >> 32) as u32);
            let (mx, my) = (f32::from_bits(w[46] as u32), f32::from_bits((w[46] >> 32) as u32));
            let done = up(w[2] as *mut _, w[39] as *mut _, w[3] as *mut _, w[15] as *mut _, jx, jy, mx, my, rw, rh);
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n % 600 == 300 && n < 6000 {
                tracing::info!(n, jx, jy, mx, my, "VICTORY_UPSCALE: jitter and motion vector scale the title gives");
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::info!(done, jx, jy, rw, rh, "VICTORY_UPSCALE: the title's FSR 4 upscale replaced by our own resampling: the first"));
            return 0;
        }
    }
    let real = FFX_REAL[2].load(std::sync::atomic::Ordering::Relaxed);
    if real == 0 {
        return 0;
    }
    // SAFETY: the loader's export of this signature.
    let real: FfxDispatch = unsafe { std::mem::transmute(real) };
    real(context, desc)
}

fn ffx_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_FFX_LOG").is_ok_and(|v| v == "1") || std::env::var_os("VICTORY_FSR_VERSION").is_some()
    })
}

fn no_fsr() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_NO_FSR").is_ok_and(|v| v == "1"))
}

impl ImportResolver for WithTitleDlls<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if our_upscale()
            && !no_fsr()
            && dll.eq_ignore_ascii_case("amd_fidelityfx_loader_xbox.dll")
            && let ImportSymbol::Name { name, .. } = symbol
            && name == "ffxDispatch"
            && let Some(real) = self
                .dlls
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(dll))
                .and_then(|(_, image)| image.export_symbol(symbol))
        {
            FFX_REAL[2].store(real, std::sync::atomic::Ordering::Relaxed);
            return Resolution::Found { address: ffx_dispatch_ours as *const () as usize, provenance: Provenance::Title };
        }
        if ffx_log()
            && dll.eq_ignore_ascii_case("amd_fidelityfx_loader_xbox.dll")
            && let ImportSymbol::Name { name, .. } = symbol
            && let Some((i, ours)) = match name.as_str() {
                "ffxCreateContext" => Some((0, ffx_create_log as *const () as usize)),
                "ffxQuery" => Some((1, ffx_query_log as *const () as usize)),
                "ffxDispatch" => Some((2, ffx_dispatch_log as *const () as usize)),
                _ => None,
            }
            && let Some(real) = self
                .dlls
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(dll))
                .and_then(|(_, image)| image.export_symbol(symbol))
        {
            FFX_REAL[i].store(real, std::sync::atomic::Ordering::Relaxed);
            return Resolution::Found { address: ours, provenance: Provenance::Title };
        }
        if no_fsr()
            && dll.eq_ignore_ascii_case("amd_fidelityfx_loader_xbox.dll")
            && let ImportSymbol::Name { name, .. } = symbol
        {
            let address = match name.as_str() {
                "ffxCreateContext" => Some(ffx_create_none as *const () as usize),
                "ffxQuery" => Some(ffx_query_none as *const () as usize),
                "ffxDispatch" => Some(ffx_dispatch_none as *const () as usize),
                "ffxDestroyContext" => Some(ffx_destroy_none as *const () as usize),
                _ => None,
            };
            if let Some(address) = address {
                return Resolution::Found { address, provenance: Provenance::Title };
            }
        }
        let found = self.inner.resolve(dll, symbol);
        if found != Resolution::Missing {
            return found;
        }
        self.dlls
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(dll))
            .and_then(|(_, image)| image.export_symbol(symbol))
            .map_or(Resolution::Missing, |address| Resolution::Found {
                address,
                provenance: Provenance::Title,
            })
    }
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::publish::write_if_changed(path, bytes)
        .with_context(|| format!("publishing {}", path.display()))
}

impl LoadedImage {
    pub fn base(&self) -> usize {
        self.module as usize
    }

    /// Parsed from the original image (imports, entry point, TLS callbacks).
    pub fn info(&self) -> &ImageInfo {
        &self.info
    }

    /// Address of an export of the image, if it has one by that name.
    pub fn export(&self, name: &str) -> Option<usize> {
        let name = CString::new(name).ok()?;
        // SAFETY: valid module handle and NUL-terminated name.
        unsafe { GetProcAddress(self.module, name.as_ptr().cast()) }
            .map(|f| f as *const () as usize)
    }

    /// Address of an export, by name or ordinal.
    pub fn export_symbol(&self, symbol: &ImportSymbol) -> Option<usize> {
        match symbol {
            ImportSymbol::Name { name, .. } => self.export(name),
            // SAFETY: MAKEINTRESOURCE-style ordinal lookup on a valid module.
            ImportSymbol::Ordinal(o) => unsafe { GetProcAddress(self.module, *o as usize as _) }
                .map(|f| f as *const () as usize),
        }
    }

    /// Fills every IAT slot of the image.
    ///
    /// Each import goes to `resolver`; whatever it cannot resolve gets an
    /// unimplemented-import stub that behaves according to `policy`.
    pub fn bind_imports(
        &self,
        resolver: &dyn ImportResolver,
        policy: UnimplementedPolicy,
    ) -> Result<BindReport> {
        let mut report = BindReport::default();
        let mut slots: Vec<(u32, usize)> = Vec::with_capacity(self.info.import_count());
        let mut unresolved: Vec<(u32, &str, &ImportSymbol)> = Vec::new();

        // Delay-load slots are bound eagerly too, so the title's own
        // delay-load helper (which would ask the host) never runs.
        for module in self.info.imports.iter().chain(&self.info.delay_imports) {
            for entry in &module.entries {
                match resolver.resolve(&module.dll, &entry.symbol) {
                    Resolution::Found {
                        address,
                        provenance,
                    } => {
                        match provenance {
                            Provenance::Hle => report.hle += 1,
                            Provenance::Host => report.host += 1,
                            Provenance::Title => report.title += 1,
                        }
                        slots.push((entry.iat_slot_rva, address));
                    }
                    Resolution::Missing => {
                        unresolved.push((entry.iat_slot_rva, &module.dll, &entry.symbol));
                    }
                }
            }
        }

        if !unresolved.is_empty() {
            let mut block = ThunkBlock::new(unresolved.len())?;
            for (slot, dll, symbol) in unresolved {
                let site: &'static ImportSite = Box::leak(Box::new(ImportSite {
                    dll: dll.to_owned(),
                    symbol: symbol.to_string(),
                    policy,
                    calls: AtomicU64::new(0),
                }));
                slots.push((slot, block.emit(site)?));
                report.missing.push(MissingImport {
                    dll: site.dll.clone(),
                    symbol: site.symbol.clone(),
                });
            }
            block.seal()?;
        }

        self.write_slots(&slots)?;
        tracing::info!(
            hle = report.hle,
            host = report.host,
            missing = report.missing.len(),
            "imports bound"
        );
        Ok(report)
    }

    /// Protects and restores each slot on its own: import tables can sit in
    /// sections with different protections (delay-load tables in `.didat`).
    fn write_slots(&self, slots: &[(u32, usize)]) -> Result<()> {
        for &(rva, address) in slots {
            let slot = (self.base() + rva as usize) as *mut u64;
            let mut old = 0;
            // SAFETY: the parser only yields slots inside the image.
            if unsafe { VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) } == 0 {
                bail!(
                    "VirtualProtect(IAT slot {rva:#x}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: inside the image, now writable, 8-byte aligned by the PE format.
            unsafe { slot.write_volatile(address as u64) };
            let mut ignored = 0;
            // SAFETY: restoring the protection we just changed.
            unsafe { VirtualProtect(slot as *const c_void, 8, old, &mut ignored) };
        }
        Ok(())
    }

    /// Calls the image's TLS callbacks with `reason` (e.g. `DLL_PROCESS_ATTACH`).
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first.
    pub unsafe fn run_tls_callbacks(&self, reason: u32) {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, std::ptr::null_mut()) }
    }

    /// # Safety
    /// See [`Self::run_tls_callbacks`].
    unsafe fn tls_callbacks(&self, reason: u32, reserved: *mut c_void) {
        let Some(tls) = &self.info.tls else { return };
        for &rva in &tls.callback_rvas {
            type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);
            // SAFETY: the RVA came from the image's own TLS directory.
            let callback: TlsCallback = unsafe { std::mem::transmute(self.base() + rva as usize) };
            // SAFETY: the caller guarantees imports are bound.
            unsafe { callback(self.module, reason, reserved) };
        }
    }

    /// Initialises a DLL as the Windows loader would: its TLS callbacks,
    /// then `DllMain(DLL_PROCESS_ATTACH)`. From then on it hears of every
    /// thread start and end (see `threads`).
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first, and the DLLs this one
    /// depends on attached.
    pub unsafe fn attach(&self) -> Result<()> {
        // SAFETY: forwarded from the caller.
        if unsafe { self.notify(DLL_PROCESS_ATTACH, true, std::ptr::null_mut()) } == Some(0) {
            bail!("DllMain returned FALSE");
        }
        crate::threads::attached(self.base());
        Ok(())
    }

    /// `DLL_PROCESS_DETACH` as `FreeLibrary` sends it (TLS callbacks, then
    /// `DllMain`); the image hears of no more threads.
    ///
    /// # Safety
    /// Runs title code. The image must have been attached (or its attach
    /// failed), and no other thread may be using it.
    pub unsafe fn detach(&self) {
        crate::threads::detached(self.base());
        // SAFETY: forwarded from the caller.
        unsafe { self.notify(DLL_PROCESS_DETACH, true, std::ptr::null_mut()) };
    }

    /// Runs the image's TLS callbacks with `reason`, then, if `dll_main` and
    /// the image is a DLL with an entry point, its `DllMain`, whose result
    /// is returned. `reserved` is the entry points' third argument.
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first.
    pub(crate) unsafe fn notify(
        &self,
        reason: u32,
        dll_main: bool,
        reserved: *mut c_void,
    ) -> Option<i32> {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, reserved) };
        if !dll_main || !self.info.is_dll() || self.info.entry_rva == 0 {
            return None;
        }
        type DllMain = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
        // SAFETY: the entry RVA came from the original image header.
        let main: DllMain =
            unsafe { std::mem::transmute(self.base() + self.info.entry_rva as usize) };
        // SAFETY: forwarded from the caller.
        Some(unsafe { main(self.module, reason, reserved) })
    }

    /// Starts the title: on a new thread with the stack size from the image
    /// header, attaches `dlls` in order (see [`Self::attach`]), runs the
    /// image's TLS callbacks (`DLL_PROCESS_ATTACH`), then its original entry
    /// point. Returns the thread so the caller can join it.
    ///
    /// # Safety
    /// Runs title code. Imports of the image and of `dlls` must be bound.
    pub unsafe fn spawn_main(
        self: Arc<Self>,
        dlls: Vec<(String, LoadedImage)>,
    ) -> Result<std::thread::JoinHandle<Result<u32>>> {
        if self.info.entry_rva == 0 {
            bail!("image has no entry point");
        }
        let stack = usize::try_from(self.info.stack_reserve)
            .unwrap_or(usize::MAX)
            .max(1 << 20);
        std::thread::Builder::new()
            .name("title-main".into())
            .stack_size(stack)
            .spawn(move || {
                for (name, dll) in &dlls {
                    // SAFETY: forwarded from the caller of `spawn_main`.
                    unsafe { dll.attach() }.with_context(|| format!("attaching {name}"))?;
                }
                // SAFETY: forwarded from the caller of `spawn_main`.
                unsafe { self.run_tls_callbacks(DLL_PROCESS_ATTACH) };
                crate::threads::attached(self.base());
                type Entry = unsafe extern "system" fn(*mut c_void) -> u32;
                // SAFETY: the entry RVA came from the original image header.
                let entry: Entry =
                    unsafe { std::mem::transmute(self.base() + self.info.entry_rva as usize) };
                // SAFETY: forwarded from the caller of `spawn_main`.
                Ok(unsafe { entry(std::ptr::null_mut()) })
            })
            .context("spawning title main thread")
    }

    /// Unmaps the image.
    ///
    /// # Safety
    /// No title code may be running or run later, and no pointer into the
    /// image may be used afterwards.
    pub unsafe fn unload(self) {
        crate::threads::unmapped(self.base());
        // SAFETY: guaranteed by the caller.
        unsafe { FreeLibrary(self.module) };
    }
}
