//! macOS doesn't start a program again for each photo: it tells the one that runs already, by calling
//! methods of the program's delegate. That one belongs to winit, which knows nothing of photos, so
//! [`prepare`] adds the methods to it.
//!
//! The window can show more colors than sRGB, but egui always asks for sRGB, each time the window gets another
//! size. [`Wide`] answers with Display P3 instead, in the class of the layer that is drawn to.

use std::{
    path::{Path, PathBuf},
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result, anyhow};
use eframe::egui::Context;
use objc2::{
    MainThreadMarker, class, ffi, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceDisplayP3, kCGColorSpaceSRGB};
use objc2_foundation::{NSArray, NSFileManager, NSURL};

static OPENED: Mutex<Option<PathBuf>> = Mutex::new(None);
static WINDOW: OnceLock<Context> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);
static WIDE: AtomicBool = AtomicBool::new(false);

/// Call this after winit has made its event loop and before that runs: photos that the program was
/// started with come before anything else.
pub fn prepare() {
    let (Some(class), Some(main)) = (AnyClass::get(c"WinitApplicationDelegate"), MainThreadMarker::new()) else {
        return; // a later version of winit. Everything else works without this
    };
    type OpenUrls = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>);
    type ShouldTerminate = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply;
    let class = ptr::from_ref(class).cast_mut();
    // SAFETY: the functions take and return what Apple documents for these methods, and the texts say the
    // same: v is nothing, Q an unsigned number, @ an object and : the name of the method.
    unsafe {
        let open = std::mem::transmute::<OpenUrls, Imp>(open_urls);
        ffi::class_addMethod(class, sel!(application:openURLs:), open, c"v@:@@".as_ptr());
        let quit = std::mem::transmute::<ShouldTerminate, Imp>(should_terminate);
        ffi::class_addMethod(class, sel!(applicationShouldTerminate:), quit, c"Q@:@".as_ptr());
    }
    // It asks what a delegate can do when it gets it.
    let program = NSApplication::sharedApplication(main);
    let delegate = program.delegate();
    program.setDelegate(None);
    program.setDelegate(delegate.as_deref());
}

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    // Of several photos in a folder the filmstrip shows the others.
    let first = urls.iter().find_map(|url| url.path());
    if let Some(path) = first {
        *OPENED.lock().unwrap_or_else(|e| e.into_inner()) = Some(PathBuf::from(path.to_string()));
        wake();
    }
}

/// Also asked when the user logs out, so this only says no if something would be lost.
extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: &NSApplication) -> NSApplicationTerminateReply {
    if !BUSY.load(Ordering::Relaxed) {
        return NSApplicationTerminateReply::TerminateNow;
    }
    QUIT.store(true, Ordering::Relaxed);
    wake();
    NSApplicationTerminateReply::TerminateCancel
}

fn wake() {
    if let Some(window) = WINDOW.get() {
        window.request_repaint();
    }
}

pub fn started(ctx: &Context) {
    let _ = WINDOW.set(ctx.clone());
}

pub fn opened() -> Option<PathBuf> {
    OPENED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

pub fn set_busy(busy: bool) {
    BUSY.store(busy, Ordering::Relaxed);
}

pub fn wants_to_quit() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

/// The Finder can put it back to where it was.
pub fn to_trash(file: &Path) -> Result<()> {
    let url = NSURL::from_file_path(file).context("macOS doesn’t understand its name")?;
    let moved = NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None);
    moved.map_err(|e| anyhow!("{}", e.localizedDescription()))
}

/// Chooses the colors of the window.
pub struct Wide(Retained<AnyObject>);

impl Wide {
    /// `view` is what winit says that the window is, after eframe has made the layer in it. `None` if that
    /// layer isn't what is expected: a later version, maybe. The window then stays as egui makes it.
    pub fn new(view: ptr::NonNull<std::ffi::c_void>) -> Option<Self> {
        MainThreadMarker::new()?;
        // SAFETY: winit promises a view, and keeping it is always allowed.
        let view: Retained<AnyObject> = unsafe { Retained::retain(view.as_ptr().cast()) }?;
        let wide = Self(view);
        (is_ready() && !wide.layers().is_empty()).then_some(wide)
    }

    /// The numbers that are drawn are in Display P3 from now on, or in sRGB. macOS turns them into what the
    /// monitor needs.
    pub fn set(&self, wide: bool) {
        WIDE.store(wide, Ordering::Relaxed);
        // SAFETY: only reads a constant.
        let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
        for layer in self.layers() {
            // SAFETY: a CAMetalLayer has this method.
            unsafe { msg_send![&layer, setColorspace: srgb.as_deref()] }
        }
    }

    fn layers(&self) -> Vec<Retained<AnyObject>> {
        let Some(class) = AnyClass::get(LAYER) else { return Vec::new() };
        // SAFETY: a view has these methods, and answers with nothing if it has no layers.
        let inside: Option<Retained<NSArray<AnyObject>>> = unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&self.0, layer];
            layer.and_then(|layer| msg_send![&layer, sublayers])
        };
        inside.map_or(Vec::new(), |all| all.iter().filter(|layer| layer.class() == class).collect())
    }
}

/// `raw-window-metal` calls the layer this, which wgpu uses to draw in a window.
const LAYER: &std::ffi::CStr = c"RawWindowMetalLayer";

/// Whether all layers of this kind take the colors from `WIDE`.
fn is_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    let Some(class) = AnyClass::get(LAYER) else { return false };
    *READY.get_or_init(|| {
        type SetColorspace = extern "C-unwind" fn(&AnyObject, Sel, Option<&CGColorSpace>);
        // SAFETY: the function takes what Apple documents for this method. The class only inherits it, so
        // nothing is replaced, and no other layers change.
        unsafe {
            let set = std::mem::transmute::<SetColorspace, Imp>(set_colorspace);
            let class = ptr::from_ref(class).cast_mut();
            ffi::class_addMethod(class, sel!(setColorspace:), set, c"v@:^{CGColorSpace=}".as_ptr()).as_bool()
        }
    })
}

extern "C-unwind" fn set_colorspace(layer: &AnyObject, _: Sel, asked: Option<&CGColorSpace>) {
    // SAFETY: only reads a constant.
    let wide = WIDE.load(Ordering::Relaxed).then(|| CGColorSpace::with_name(Some(unsafe { kCGColorSpaceDisplayP3 })));
    let wide = wide.flatten();
    // SAFETY: this is only a method of layers that inherit from this class.
    unsafe { msg_send![super(layer, class!(CAMetalLayer)), setColorspace: wide.as_deref().or(asked)] }
}

#[cfg(test)]
mod tests {
    use eframe::wgpu;

    use super::*;

    type Card = (wgpu::Adapter, wgpu::Device, wgpu::Queue);

    /// A layer like the one in the window, but without a window. The first one keeps the others alive.
    fn surface() -> Option<(Retained<AnyObject>, raw_window_metal::Layer, wgpu::Surface<'static>, Card)> {
        // SAFETY: all of these are layers, for as long as they are used.
        let (outer, layer) = unsafe {
            let outer: Retained<AnyObject> = msg_send![class!(CALayer), new];
            let layer = raw_window_metal::Layer::from_ca_layer(ptr::NonNull::from(&*outer).cast());
            (outer, layer)
        };
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer.as_ptr().as_ptr());
        // SAFETY: the layer is there until the end.
        let surface = unsafe { instance.create_surface_unsafe(target) }.unwrap();
        let options = wgpu::RequestAdapterOptions { compatible_surface: Some(&surface), ..Default::default() };
        let adapter = pollster::block_on(instance.request_adapter(&options)).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        Some((outer, layer, surface, (adapter, device, queue)))
    }

    /// That stopped the program before `vendor/wgpu-core` was changed: the window gets another size
    /// while a photo is opened, exported or denoised.
    #[test]
    fn the_window_can_change_its_size_while_something_is_computed() {
        use std::sync::{atomic::{AtomicBool, AtomicU32}, mpsc};
        let Some((_outer, _layer, surface, (adapter, device, queue))) = surface() else { return };
        let (done, answers) = (AtomicBool::new(false), AtomicU32::new(0));
        std::thread::scope(|scope| {
            let work = scope.spawn(|| {
                let usage = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
                while !done.load(Ordering::Relaxed) {
                    let descriptor = wgpu::BufferDescriptor { label: None, size: 1 << 22, usage, mapped_at_creation: false };
                    let buffer = device.create_buffer(&descriptor);
                    let mut encoder = device.create_command_encoder(&Default::default());
                    encoder.clear_buffer(&buffer, 0, None);
                    queue.submit([encoder.finish()]);
                    let (tell, told) = mpsc::channel();
                    buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| _ = tell.send(result));
                    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    // An answer that never comes would be lost pixels, or an export that never ends.
                    told.recv_timeout(std::time::Duration::from_secs(10)).expect("an answer").unwrap();
                    answers.fetch_add(1, Ordering::Relaxed);
                }
            });
            // Other tests keep the graphics card busy, too, so wait until there really was some work.
            let mut i = 0;
            while i < 500 || (answers.load(Ordering::Relaxed) < 50 && !work.is_finished()) {
                i += 1;
                let config = surface.get_default_config(&adapter, 100 + i % 7, 100).unwrap();
                let shown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| surface.configure(&device, &config)));
                if shown.is_err() {
                    done.store(true, Ordering::Relaxed);
                    panic!("change {i} failed");
                }
            }
            done.store(true, Ordering::Relaxed);
            work.join().unwrap();
        });
    }

    #[test]
    fn the_window_keeps_its_colors_whatever_egui_asks_for() {
        let Some((_outer, layer, surface, (adapter, device, _queue))) = surface() else { return };
        let space = |size: u32| {
            surface.configure(&device, &surface.get_default_config(&adapter, size, size).unwrap());
            // SAFETY: a CAMetalLayer has this method.
            let space: Option<Retained<AnyObject>> =
                unsafe { msg_send![layer.as_ptr().cast::<AnyObject>().as_ref(), colorspace] };
            // SAFETY: that is what it answers with.
            let space = space.map(|space| unsafe { &*Retained::into_raw(space).cast::<CGColorSpace>() });
            CGColorSpace::name(space).unwrap().to_string()
        };
        assert_eq!(space(100), "kCGColorSpaceSRGB");
        assert!(is_ready());
        assert_eq!(space(100), "kCGColorSpaceSRGB", "nothing changes before it is chosen");
        WIDE.store(true, Ordering::Relaxed);
        assert_eq!([space(100), space(200)], ["kCGColorSpaceDisplayP3"; 2]);
        WIDE.store(false, Ordering::Relaxed);
        assert_eq!(space(200), "kCGColorSpaceSRGB");
    }
}
