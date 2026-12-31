//! KWin Wayland popup backend for per-element glass surfaces.
//!
//! The popup is a separate xdg surface above Discord's main surface. KWin's
//! background-effect protocol blurs the parent content behind it. The popup
//! buffer is a translucent Mocha material; foreground element bounds are
//! removed from both the buffer and blur region so the original text/icons
//! show through sharply.

use std::{
   cell::RefCell,
   ffi::{
      CStr,
      c_char,
      c_int,
      c_void,
   },
   ptr,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicU32,
         Ordering,
      },
   },
};

use super::glass_wayland::{
   self,
   Frame,
   Panel,
   Rect,
};
use crate::os::DesktopOs;

#[repr(C)]
struct Message {
   name:      *const c_char,
   signature: *const c_char,
   types:     *const *const Interface,
}

#[repr(C)]
struct Interface {
   name:         *const c_char,
   version:      c_int,
   method_count: c_int,
   methods:      *const Message,
   event_count:  c_int,
   events:       *const Message,
}

type MarshalFn =
   unsafe extern "C" fn(*mut c_void, u32, *const Interface, u32, u32, *mut u64) -> *mut c_void;
type CreateQueueFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type CreateWrapperFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type DestroyWrapperFn = unsafe extern "C" fn(*mut c_void);
type SetQueueFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
type GetVersionFn = unsafe extern "C" fn(*mut c_void) -> u32;
type AddListenerFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> c_int;
type DispatchPendingFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type FlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type RoundtripQueueFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type GetDisplayFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

struct Api {
   create_queue:     CreateQueueFn,
   create_wrapper:   CreateWrapperFn,
   destroy_wrapper:  DestroyWrapperFn,
   set_queue:        SetQueueFn,
   get_version:      GetVersionFn,
   add_listener:     AddListenerFn,
   dispatch_pending: DispatchPendingFn,
   flush:            FlushFn,
   roundtrip_queue:  RoundtripQueueFn,
   get_display:      GetDisplayFn,
   marshal:          MarshalFn,
   registry:         *const Interface,
   compositor:       *const Interface,
   surface:          *const Interface,
   region:           *const Interface,
   shm:              *const Interface,
   shm_pool:         *const Interface,
   buffer:           *const Interface,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

#[derive(Clone, Copy)]
struct Protocol {
   xdg_wm_base:    *const Interface,
   xdg_positioner: *const Interface,
   xdg_surface:    *const Interface,
   xdg_popup:      *const Interface,
   ext_manager:    *const Interface,
   ext_effect:     *const Interface,
   kde_manager:    *const Interface,
   kde_blur:       *const Interface,
}

unsafe impl Send for Protocol {}
unsafe impl Sync for Protocol {}

const REGISTRY_BIND: u32 = 0;
const DISPLAY_GET_REGISTRY: u32 = 1;
const COMPOSITOR_CREATE_SURFACE: u32 = 0;
const COMPOSITOR_CREATE_REGION: u32 = 1;
const SURFACE_DESTROY: u32 = 0;
const SURFACE_ATTACH: u32 = 1;
const SURFACE_DAMAGE: u32 = 2;
const SURFACE_SET_INPUT_REGION: u32 = 5;
const SURFACE_COMMIT: u32 = 6;
const SURFACE_SET_BUFFER_SCALE: u32 = 8;
const REGION_DESTROY: u32 = 0;
const REGION_ADD: u32 = 1;
const REGION_SUBTRACT: u32 = 2;
const SHM_CREATE_POOL: u32 = 0;
const SHM_POOL_CREATE_BUFFER: u32 = 0;
const SHM_POOL_DESTROY: u32 = 1;
const BUFFER_DESTROY: u32 = 0;
const XDG_WM_BASE_CREATE_POSITIONER: u32 = 1;
const XDG_WM_BASE_GET_XDG_SURFACE: u32 = 2;
const XDG_POSITIONER_DESTROY: u32 = 0;
const XDG_POSITIONER_SET_SIZE: u32 = 1;
const XDG_POSITIONER_SET_ANCHOR_RECT: u32 = 2;
const XDG_POSITIONER_SET_ANCHOR: u32 = 3;
const XDG_POSITIONER_SET_GRAVITY: u32 = 4;
const XDG_POSITIONER_SET_CONSTRAINT_ADJUSTMENT: u32 = 5;
const XDG_SURFACE_DESTROY: u32 = 0;
const XDG_SURFACE_GET_POPUP: u32 = 2;
const XDG_SURFACE_SET_WINDOW_GEOMETRY: u32 = 3;
const XDG_SURFACE_ACK_CONFIGURE: u32 = 4;
const XDG_POPUP_DESTROY: u32 = 0;
const XDG_POPUP_REPOSITION: u32 = 2;
const EXT_MANAGER_GET_EFFECT: u32 = 1;
const EXT_EFFECT_DESTROY: u32 = 0;
const EXT_EFFECT_SET_REGION: u32 = 1;
const KDE_BLUR_SET_REGION: u32 = 1;
const KDE_BLUR_COMMIT: u32 = 0;
const KDE_BLUR_RELEASE: u32 = 2;
const KDE_MANAGER_CREATE: u32 = 0;
const KDE_MANAGER_UNSET: u32 = 1;
const MARSHAL_DESTROY: u32 = 1;
const WL_SHM_FORMAT_ARGB8888: u32 = 0;

const EXT_MANAGER_NAME: &CStr = c"ext_background_effect_manager_v1";
const KDE_MANAGER_NAME: &CStr = c"org_kde_kwin_blur_manager";
const COMPOSITOR_NAME: &CStr = c"wl_compositor";
const SHM_NAME: &CStr = c"wl_shm";
const XDG_WM_BASE_NAME: &CStr = c"xdg_wm_base";

static GLOBAL_COMPOSITOR: AtomicU32 = AtomicU32::new(0);
static GLOBAL_COMPOSITOR_VERSION: AtomicU32 = AtomicU32::new(0);
static GLOBAL_SHM: AtomicU32 = AtomicU32::new(0);
static GLOBAL_XDG_WM_BASE: AtomicU32 = AtomicU32::new(0);
static GLOBAL_XDG_WM_BASE_VERSION: AtomicU32 = AtomicU32::new(0);
static GLOBAL_EXT_MANAGER: AtomicU32 = AtomicU32::new(0);
static NEXT_REPOSITION_TOKEN: AtomicU32 = AtomicU32::new(1);
static GLOBAL_KDE_MANAGER: AtomicU32 = AtomicU32::new(0);
static REPORTED_NO_BLUR: AtomicBool = AtomicBool::new(false);
static EXT_CAN_BLUR_NOW: AtomicBool = AtomicBool::new(false);

/// Resolves a libwayland symbol to its declared C ABI type.
///
/// # Safety
/// `found` must point to a function with the exact signature `F`.
unsafe fn function<F: Copy>(found: *mut c_void) -> F {
   // SAFETY: guaranteed by the caller's symbol/signature pairing.
   unsafe { std::mem::transmute_copy::<*mut c_void, F>(&found) }
}

fn api() -> Option<&'static Api> {
   static API: OnceLock<Option<Api>> = OnceLock::new();
   API.get_or_init(|| unsafe {
      let library = libc::dlopen(c"libwayland-client.so.0".as_ptr(), libc::RTLD_NOW);
      if library.is_null() {
         return None;
      }
      let symbol = |name: &CStr| {
         let found = libc::dlsym(library, name.as_ptr());
         (!found.is_null()).then_some(found)
      };
      Some(Api {
         create_queue:     function::<CreateQueueFn>(symbol(c"wl_display_create_queue")?),
         create_wrapper:   function::<CreateWrapperFn>(symbol(c"wl_proxy_create_wrapper")?),
         destroy_wrapper:  function::<DestroyWrapperFn>(symbol(c"wl_proxy_wrapper_destroy")?),
         set_queue:        function::<SetQueueFn>(symbol(c"wl_proxy_set_queue")?),
         get_version:      function::<GetVersionFn>(symbol(c"wl_proxy_get_version")?),
         add_listener:     function::<AddListenerFn>(symbol(c"wl_proxy_add_listener")?),
         dispatch_pending: function::<DispatchPendingFn>(symbol(
            c"wl_display_dispatch_queue_pending",
         )?),
         flush:            function::<FlushFn>(symbol(c"wl_display_flush")?),
         get_display:      function::<GetDisplayFn>(symbol(c"wl_proxy_get_display")?),
         roundtrip_queue:  function::<RoundtripQueueFn>(symbol(c"wl_display_roundtrip_queue")?),
         marshal:          function::<MarshalFn>(symbol(c"wl_proxy_marshal_array_flags")?),
         registry:         symbol(c"wl_registry_interface")?.cast(),
         compositor:       symbol(c"wl_compositor_interface")?.cast(),
         surface:          symbol(c"wl_surface_interface")?.cast(),
         region:           symbol(c"wl_region_interface")?.cast(),
         shm:              symbol(c"wl_shm_interface")?.cast(),
         shm_pool:         symbol(c"wl_shm_pool_interface")?.cast(),
         buffer:           symbol(c"wl_buffer_interface")?.cast(),
      })
   })
   .as_ref()
}

fn msg(name: &'static CStr, signature: &'static CStr, types: Vec<*const Interface>) -> Message {
   let types: &'static mut [*const Interface] = types.leak();
   Message {
      name:      name.as_ptr(),
      signature: signature.as_ptr(),
      types:     if types.is_empty() {
         ptr::null()
      } else {
         types.as_ptr()
      },
   }
}

fn iface(
   name: &'static CStr,
   version: c_int,
   methods: Vec<Message>,
   events: Vec<Message>,
) -> *const Interface {
   let methods: &'static mut [Message] = methods.leak();
   let events: &'static mut [Message] = events.leak();
   Box::leak(Box::new(Interface {
      name: name.as_ptr(),
      version,
      method_count: c_int::try_from(methods.len()).unwrap_or(0),
      methods: methods.as_ptr(),
      event_count: c_int::try_from(events.len()).unwrap_or(0),
      events: if events.is_empty() {
         ptr::null()
      } else {
         events.as_ptr()
      },
   }))
}

fn protocol(api: &Api) -> &'static Protocol {
   static PROTOCOL: OnceLock<Protocol> = OnceLock::new();
   PROTOCOL.get_or_init(|| {
      let xdg_positioner = iface(
         c"xdg_positioner",
         6,
         vec![
            msg(c"destroy", c"", vec![]),
            msg(c"set_size", c"ii", vec![]),
            msg(c"set_anchor_rect", c"iiii", vec![]),
            msg(c"set_anchor", c"u", vec![]),
            msg(c"set_gravity", c"u", vec![]),
            msg(c"set_constraint_adjustment", c"u", vec![]),
            msg(c"set_offset", c"ii", vec![]),
            msg(c"set_reactive", c"", vec![]),
            msg(c"set_parent_size", c"ii", vec![]),
            msg(c"set_parent_configure", c"u", vec![]),
         ],
         vec![],
      );

      // xdg_surface and xdg_popup refer to each other in their interface
      // metadata. Allocate the surface interface first, then fill it after
      // the popup interface exists.
      let xdg_surface = iface(c"xdg_surface", 6, vec![], vec![]);
      let xdg_popup = iface(
         c"xdg_popup",
         6,
         vec![
            msg(c"destroy", c"", vec![]),
            msg(c"grab", c"ou", vec![ptr::null()]),
            msg(c"reposition", c"ou", vec![xdg_positioner]),
         ],
         vec![
            msg(c"configure", c"iiii", vec![]),
            msg(c"popup_done", c"", vec![]),
            msg(c"repositioned", c"u", vec![]),
         ],
      );
      unsafe {
         set_iface(
            xdg_surface,
            vec![
               msg(c"destroy", c"", vec![]),
               msg(c"get_toplevel", c"n", vec![ptr::null()]),
               msg(c"get_popup", c"n?oo", vec![
                  xdg_popup,
                  xdg_surface,
                  xdg_positioner,
               ]),
               msg(c"set_window_geometry", c"iiii", vec![]),
               msg(c"ack_configure", c"u", vec![]),
            ],
            vec![msg(c"configure", c"u", vec![])],
         );
      }

      let xdg_wm_base = iface(
         c"xdg_wm_base",
         6,
         vec![
            msg(c"destroy", c"", vec![]),
            msg(c"create_positioner", c"n", vec![xdg_positioner]),
            msg(c"get_xdg_surface", c"no", vec![xdg_surface, api.surface]),
            msg(c"pong", c"u", vec![]),
         ],
         vec![msg(c"ping", c"u", vec![])],
      );
      let ext_effect = iface(
         c"ext_background_effect_surface_v1",
         1,
         vec![
            msg(c"destroy", c"", vec![]),
            msg(c"set_blur_region", c"?o", vec![api.region]),
         ],
         vec![],
      );
      let ext_manager = iface(
         EXT_MANAGER_NAME,
         1,
         vec![
            msg(c"destroy", c"", vec![]),
            msg(c"get_background_effect", c"no", vec![
               ext_effect,
               api.surface,
            ]),
         ],
         vec![msg(c"capabilities", c"u", vec![])],
      );
      let kde_blur = iface(
         c"org_kde_kwin_blur",
         1,
         vec![
            msg(c"commit", c"", vec![]),
            msg(c"set_region", c"?o", vec![api.region]),
            msg(c"release", c"", vec![]),
         ],
         vec![],
      );
      let kde_manager = iface(
         KDE_MANAGER_NAME,
         1,
         vec![
            msg(c"create", c"no", vec![kde_blur, api.surface]),
            msg(c"unset", c"o", vec![api.surface]),
         ],
         vec![],
      );
      Protocol {
         xdg_wm_base,
         xdg_positioner,
         xdg_surface,
         xdg_popup,
         ext_manager,
         ext_effect,
         kde_manager,
         kde_blur,
      }
   })
}

unsafe fn set_iface(interface: *const Interface, methods: Vec<Message>, events: Vec<Message>) {
   let methods: &'static mut [Message] = methods.leak();
   let events: &'static mut [Message] = events.leak();
   // SAFETY: this placeholder is leaked during OnceLock initialization and
   // is not visible to any libwayland request until after these fields fill.
   let interface = unsafe { &mut *(interface as *mut Interface) };
   interface.method_count = c_int::try_from(methods.len()).unwrap_or(0);
   interface.methods = methods.as_ptr();
   interface.event_count = c_int::try_from(events.len()).unwrap_or(0);
   interface.events = if events.is_empty() {
      ptr::null()
   } else {
      events.as_ptr()
   };
}
unsafe fn marshal(
   api: &Api,
   proxy: *mut c_void,
   opcode: u32,
   interface: *const Interface,
   flags: u32,
   args: &mut [u64],
) -> *mut c_void {
   let mut none = [0_u64];
   let args = if args.is_empty() { &mut none[..] } else { args };
   let version = unsafe { (api.get_version)(proxy) };
   unsafe { (api.marshal)(proxy, opcode, interface, version, flags, args.as_mut_ptr()) }
}

unsafe fn bind(
   api: &Api,
   registry: *mut c_void,
   name: u32,
   interface: *const Interface,
   version: u32,
) -> *mut c_void {
   let interface_name = unsafe { (*interface).name };
   let mut args = [
      u64::from(name),
      interface_name as u64,
      u64::from(version),
      0,
   ];
   // This is the protocol version assigned to the newly bound proxy;
   // the registry proxy's own version does not control the new object's API.
   unsafe {
      (api.marshal)(
         registry,
         REGISTRY_BIND,
         interface,
         version,
         0,
         args.as_mut_ptr(),
      )
   }
}

struct Buffer {
   proxy:    *mut c_void,
   data:     *mut u8,
   len:      usize,
   width:    u32,
   height:   u32,
   released: bool,
}

struct Popup {
   surface:          *mut c_void,
   xdg_surface:      *mut c_void,
   popup:            *mut c_void,
   positioner:       *mut c_void,
   blur_object:      *mut c_void,
   blur_is_kde:      bool,
   requested:        Panel,
   /// Parent scene pixels per Wayland logical pixel.
   scale:            f32,
   /// Integer buffer scale used by wl_surface.set_buffer_scale.
   buffer_scale:     f32,
   actual_x:         i32,
   actual_y:         i32,
   actual_width:     i32,
   actual_height:    i32,
   configure_serial: Option<u32>,
   configured:       bool,
   render_nudges:    u8,
   done:             bool,
   buffer:           Option<Box<Buffer>>,
   material_hash:    u64,
   region_hash:      u64,
}

impl Popup {
   fn new(panel: Panel, scale: f32) -> Self {
      Self {
         surface: ptr::null_mut(),
         xdg_surface: ptr::null_mut(),
         popup: ptr::null_mut(),
         positioner: ptr::null_mut(),
         blur_object: ptr::null_mut(),
         blur_is_kde: false,
         requested: panel,
         scale,
         buffer_scale: scale.ceil().clamp(1.0, 4.0),
         actual_x: (panel.bounds.x / scale).round() as i32,
         actual_y: (panel.bounds.y / scale).round() as i32,
         actual_width: (panel.bounds.width / scale).round() as i32,
         actual_height: (panel.bounds.height / scale).round() as i32,
         configure_serial: None,
         configured: false,
         render_nudges: 0,
         done: false,
         buffer: None,
         material_hash: 0,
         region_hash: 0,
      }
   }
}

struct State {
   api:             &'static Api,
   protocol:        &'static Protocol,
   display:         *mut c_void,
   queue:           *mut c_void,
   registry:        *mut c_void,
   compositor:      *mut c_void,
   shm:             *mut c_void,
   wm_base:         *mut c_void,
   wm_base_version: u32,
   blur_manager:    *mut c_void,
   blur_is_kde:     bool,
   popups:          Vec<Box<Popup>>,
   retired_buffers: Vec<Box<Buffer>>,
}

thread_local! {
   static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

#[repr(C)]
struct RegistryListener {
   global:        unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const c_char, u32),
   global_remove: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

#[repr(C)]
struct XdgSurfaceListener {
   configure: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

#[repr(C)]
struct XdgPopupListener {
   configure:    unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32, i32, i32),
   popup_done:   unsafe extern "C" fn(*mut c_void, *mut c_void),
   repositioned: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

#[repr(C)]
struct BufferListener {
   release: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

#[repr(C)]
struct ExtManagerListener {
   capabilities: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

unsafe extern "C" fn ext_capabilities(_data: *mut c_void, _manager: *mut c_void, flags: u32) {
   EXT_CAN_BLUR_NOW.store(flags & 1 != 0, Ordering::Release);
}

static EXT_MANAGER_LISTENER: ExtManagerListener = ExtManagerListener {
   capabilities: ext_capabilities,
};

unsafe extern "C" fn registry_global(
   _data: *mut c_void,
   _registry: *mut c_void,
   name: u32,
   interface: *const c_char,
   version: u32,
) {
   if interface.is_null() {
      return;
   }
   let interface = unsafe { CStr::from_ptr(interface) };
   let slot = if interface == COMPOSITOR_NAME {
      GLOBAL_COMPOSITOR_VERSION.store(version, Ordering::Release);
      &GLOBAL_COMPOSITOR
   } else if interface == SHM_NAME {
      &GLOBAL_SHM
   } else if interface == XDG_WM_BASE_NAME {
      GLOBAL_XDG_WM_BASE_VERSION.store(version, Ordering::Release);
      &GLOBAL_XDG_WM_BASE
   } else if interface == EXT_MANAGER_NAME {
      &GLOBAL_EXT_MANAGER
   } else if interface == KDE_MANAGER_NAME {
      &GLOBAL_KDE_MANAGER
   } else {
      return;
   };
   slot.store(name, Ordering::Release);
}

unsafe extern "C" fn registry_global_remove(
   _data: *mut c_void,
   _registry: *mut c_void,
   _name: u32,
) {
}

static REGISTRY_LISTENER: RegistryListener = RegistryListener {
   global:        registry_global,
   global_remove: registry_global_remove,
};

unsafe extern "C" fn wm_ping(_data: *mut c_void, proxy: *mut c_void, serial: u32) {
   if let Some(api) = api() {
      let mut args = [u64::from(serial)];
      let _ = unsafe { marshal(api, proxy, 3, ptr::null(), 0, &mut args) };
   }
}

type WmBaseListener = unsafe extern "C" fn(*mut c_void, *mut c_void, u32);
static WM_BASE_LISTENER: [WmBaseListener; 1] = [wm_ping];

unsafe extern "C" fn popup_surface_configure(data: *mut c_void, proxy: *mut c_void, serial: u32) {
   let _ = proxy;
   if let Some(popup) = unsafe { (data as *mut Popup).as_mut() } {
      popup.configure_serial = Some(serial);
   }
}

unsafe extern "C" fn popup_configure(
   data: *mut c_void,
   proxy: *mut c_void,
   x: i32,
   y: i32,
   width: i32,
   height: i32,
) {
   let _ = proxy;
   if let Some(popup) = unsafe { (data as *mut Popup).as_mut() } {
      if width > 0 && height > 0 {
         popup.actual_x = x;
         popup.actual_y = y;
         popup.actual_width = width;
         popup.actual_height = height;
      }
   }
}

unsafe extern "C" fn popup_done(data: *mut c_void, _proxy: *mut c_void) {
   if let Some(popup) = unsafe { (data as *mut Popup).as_mut() } {
      popup.done = true;
   }
}

unsafe extern "C" fn popup_repositioned(_data: *mut c_void, _proxy: *mut c_void, _token: u32) {}

static XDG_SURFACE_LISTENER: XdgSurfaceListener = XdgSurfaceListener {
   configure: popup_surface_configure,
};
static XDG_POPUP_LISTENER: XdgPopupListener = XdgPopupListener {
   configure: popup_configure,
   popup_done,
   repositioned: popup_repositioned,
};

unsafe extern "C" fn buffer_release(data: *mut c_void, _proxy: *mut c_void) {
   if let Some(buffer) = unsafe { (data as *mut Buffer).as_mut() } {
      buffer.released = true;
   }
}
static BUFFER_LISTENER: BufferListener = BufferListener {
   release: buffer_release,
};

impl State {
   fn new() -> Option<Self> {
      let api = api()?;
      let parent = glass_wayland::parent_xdg_surface();
      if parent.is_null() {
         return None;
      }
      let display = unsafe { (api.get_display)(parent) };
      if display.is_null() {
         return None;
      }
      let queue = unsafe { (api.create_queue)(display) };
      if queue.is_null() {
         return None;
      }
      let wrapper = unsafe { (api.create_wrapper)(display) };
      if wrapper.is_null() {
         return None;
      }
      unsafe { (api.set_queue)(wrapper, queue) };
      let mut args = [0_u64];
      let registry = unsafe {
         (api.marshal)(
            wrapper,
            DISPLAY_GET_REGISTRY,
            api.registry,
            1,
            0,
            args.as_mut_ptr(),
         )
      };
      unsafe { (api.destroy_wrapper)(wrapper) };
      if registry.is_null() {
         return None;
      }
      unsafe {
         (api.add_listener)(
            registry,
            (&raw const REGISTRY_LISTENER).cast(),
            ptr::null_mut(),
         );
         // The registry list belongs to this private queue. Read it once now;
         // future frame callbacks only dispatch already-pending events.
         if (api.roundtrip_queue)(display, queue) < 0 {
            return None;
         }
      }
      Some(Self {
         api,
         protocol: protocol(api),
         display,
         queue,
         registry,
         compositor: ptr::null_mut(),
         shm: ptr::null_mut(),
         wm_base: ptr::null_mut(),
         wm_base_version: 0,
         blur_manager: ptr::null_mut(),
         blur_is_kde: false,
         popups: Vec::new(),
         retired_buffers: Vec::new(),
      })
   }

   fn bind_globals(&mut self) {
      unsafe { (self.api.dispatch_pending)(self.display, self.queue) };
      if self.compositor.is_null() {
         let name = GLOBAL_COMPOSITOR.load(Ordering::Acquire);
         if name != 0 {
            let version = GLOBAL_COMPOSITOR_VERSION.load(Ordering::Acquire).min(4);
            if version >= 3 {
               self.compositor =
                  unsafe { bind(self.api, self.registry, name, self.api.compositor, version) };
            } else if !REPORTED_NO_BLUR.swap(true, Ordering::Relaxed) {
               log::warn!("liquid glass: Wayland compositor is too old for buffer scaling");
            }
         }
      }
      if self.shm.is_null() {
         let name = GLOBAL_SHM.load(Ordering::Acquire);
         if name != 0 {
            self.shm = unsafe { bind(self.api, self.registry, name, self.api.shm, 1) };
         }
      }
      if self.wm_base.is_null() {
         let name = GLOBAL_XDG_WM_BASE.load(Ordering::Acquire);
         let version = GLOBAL_XDG_WM_BASE_VERSION.load(Ordering::Acquire).min(6);
         if name != 0 && version != 0 {
            self.wm_base = unsafe {
               bind(
                  self.api,
                  self.registry,
                  name,
                  self.protocol.xdg_wm_base,
                  version,
               )
            };
            if !self.wm_base.is_null() {
               self.wm_base_version = version;
               unsafe {
                  (self.api.add_listener)(
                     self.wm_base,
                     (&raw const WM_BASE_LISTENER).cast(),
                     ptr::null_mut(),
                  );
               }
            }
         }
      }
      if self.blur_manager.is_null() {
         let ext = GLOBAL_EXT_MANAGER.load(Ordering::Acquire);
         let kde = GLOBAL_KDE_MANAGER.load(Ordering::Acquire);
         if ext != 0 {
            self.blur_manager =
               unsafe { bind(self.api, self.registry, ext, self.protocol.ext_manager, 1) };
            self.blur_is_kde = false;
            if !self.blur_manager.is_null() {
               unsafe {
                  (self.api.add_listener)(
                     self.blur_manager,
                     (&raw const EXT_MANAGER_LISTENER).cast(),
                     ptr::null_mut(),
                  );
                  // KWin sends the initial capability event in response to
                  // binding. Read it on our private queue before deciding
                  // whether the overlay can be created.
                  let _ = (self.api.roundtrip_queue)(self.display, self.queue);
               }
            }
         } else if kde != 0 {
            self.blur_manager =
               unsafe { bind(self.api, self.registry, kde, self.protocol.kde_manager, 1) };
            self.blur_is_kde = true;
            EXT_CAN_BLUR_NOW.store(true, Ordering::Release);
         }
      }
      if self.blur_manager.is_null() && !REPORTED_NO_BLUR.swap(true, Ordering::Relaxed) {
         log::warn!(
            "liquid glass: no KWin background-blur protocol is available; keeping the native \
             panel fill visible"
         );
      }
   }

   fn ready(&self) -> bool {
      !self.compositor.is_null()
         && !self.shm.is_null()
         && !self.wm_base.is_null()
         && !self.blur_manager.is_null()
         && (self.blur_is_kde || EXT_CAN_BLUR_NOW.load(Ordering::Acquire))
   }

   unsafe fn request(
      &self,
      proxy: *mut c_void,
      opcode: u32,
      interface: *const Interface,
      args: &mut [u64],
   ) -> *mut c_void {
      unsafe { marshal(self.api, proxy, opcode, interface, 0, args) }
   }

   unsafe fn destroy_request(&self, proxy: *mut c_void, opcode: u32) {
      if !proxy.is_null() {
         let mut args = [0_u64];
         unsafe {
            marshal(
               self.api,
               proxy,
               opcode,
               ptr::null(),
               MARSHAL_DESTROY,
               &mut args,
            );
         }
      }
   }

   fn create_positioner(&self, panel: Panel, scale: f32) -> Option<*mut c_void> {
      let x = (panel.bounds.x / scale).round() as i32;
      let y = (panel.bounds.y / scale).round() as i32;
      let width = (panel.bounds.width / scale).ceil().max(1.0) as i32;
      let height = (panel.bounds.height / scale).ceil().max(1.0) as i32;
      unsafe {
         let mut args = [0_u64];
         let positioner = self.request(
            self.wm_base,
            XDG_WM_BASE_CREATE_POSITIONER,
            self.protocol.xdg_positioner,
            &mut args,
         );
         if positioner.is_null() {
            return None;
         }
         let mut size = [width as u64, height as u64];
         self.request(positioner, XDG_POSITIONER_SET_SIZE, ptr::null(), &mut size);
         let mut anchor_rect = [x as u64, y as u64, 1, 1];
         self.request(
            positioner,
            XDG_POSITIONER_SET_ANCHOR_RECT,
            ptr::null(),
            &mut anchor_rect,
         );
         let mut anchor = [5_u64]; // top-left
         self.request(
            positioner,
            XDG_POSITIONER_SET_ANCHOR,
            ptr::null(),
            &mut anchor,
         );
         let mut gravity = [8_u64]; // bottom-right from the panel's top-left anchor
         self.request(
            positioner,
            XDG_POSITIONER_SET_GRAVITY,
            ptr::null(),
            &mut gravity,
         );
         let mut constraints = [0_u64];
         self.request(
            positioner,
            XDG_POSITIONER_SET_CONSTRAINT_ADJUSTMENT,
            ptr::null(),
            &mut constraints,
         );
         Some(positioner)
      }
   }

   fn create_popup(&mut self, panel: Panel, scale: f32) -> Option<Box<Popup>> {
      let panel_rect = Rect {
         x:      panel.bounds.x / scale,
         y:      panel.bounds.y / scale,
         width:  panel.bounds.width / scale,
         height: panel.bounds.height / scale,
      };
      let x = panel_rect.x.round() as i32;
      let y = panel_rect.y.round() as i32;
      let width = panel_rect.width.ceil().max(1.0) as i32;
      let height = panel_rect.height.ceil().max(1.0) as i32;
      let mut popup = Box::new(Popup::new(panel, scale));
      popup.actual_x = x;
      popup.actual_y = y;
      popup.actual_width = width;
      popup.actual_height = height;
      popup.positioner = self.create_positioner(panel, scale)?;
      let ptr = (&mut *popup) as *mut Popup;

      unsafe {
         let mut surface_args = [0_u64];
         popup.surface = self.request(
            self.compositor,
            COMPOSITOR_CREATE_SURFACE,
            self.api.surface,
            &mut surface_args,
         );
         if popup.surface.is_null() {
            self.destroy_popup(popup);
            return None;
         }

         let mut scale_args = [popup.buffer_scale as u64];
         self.request(
            popup.surface,
            SURFACE_SET_BUFFER_SCALE,
            ptr::null(),
            &mut scale_args,
         );
         let mut input_region_args = [0_u64];
         let input_region = self.request(
            self.compositor,
            COMPOSITOR_CREATE_REGION,
            self.api.region,
            &mut input_region_args,
         );
         if input_region.is_null() {
            self.destroy_popup(popup);
            return None;
         }
         let mut input_args = [input_region as u64];
         self.request(
            popup.surface,
            SURFACE_SET_INPUT_REGION,
            ptr::null(),
            &mut input_args,
         );
         self.destroy_request(input_region, REGION_DESTROY);

         let mut xdg_surface_args = [0_u64, popup.surface as u64];
         popup.xdg_surface = self.request(
            self.wm_base,
            XDG_WM_BASE_GET_XDG_SURFACE,
            self.protocol.xdg_surface,
            &mut xdg_surface_args,
         );
         if popup.xdg_surface.is_null() {
            self.destroy_popup(popup);
            return None;
         }

         let parent = glass_wayland::parent_xdg_surface();
         let mut popup_args = [0_u64, parent as u64, popup.positioner as u64];
         popup.popup = self.request(
            popup.xdg_surface,
            XDG_SURFACE_GET_POPUP,
            self.protocol.xdg_popup,
            &mut popup_args,
         );
         if popup.popup.is_null() {
            self.destroy_popup(popup);
            return None;
         }

         (self.api.add_listener)(
            popup.xdg_surface,
            (&raw const XDG_SURFACE_LISTENER).cast(),
            ptr.cast(),
         );
         (self.api.add_listener)(
            popup.popup,
            (&raw const XDG_POPUP_LISTENER).cast(),
            ptr.cast(),
         );

         let mut geometry_args = [0, 0, width as u64, height as u64];
         self.request(
            popup.xdg_surface,
            XDG_SURFACE_SET_WINDOW_GEOMETRY,
            ptr::null(),
            &mut geometry_args,
         );

         if !self.blur_manager.is_null() {
            if self.blur_is_kde {
               let mut blur_args = [0_u64, popup.surface as u64];
               popup.blur_object = self.request(
                  self.blur_manager,
                  KDE_MANAGER_CREATE,
                  self.protocol.kde_blur,
                  &mut blur_args,
               );
            } else {
               let mut blur_args = [0_u64, popup.surface as u64];
               popup.blur_object = self.request(
                  self.blur_manager,
                  EXT_MANAGER_GET_EFFECT,
                  self.protocol.ext_effect,
                  &mut blur_args,
               );
            }
            popup.blur_is_kde = self.blur_is_kde;
         }
         if popup.blur_object.is_null() {
            self.destroy_popup(popup);
            return None;
         }

         // Destroy the positioner after get_popup; the server copied its data.
         self.destroy_request(popup.positioner, XDG_POSITIONER_DESTROY);
         popup.positioner = ptr::null_mut();

         let mut commit = [0_u64];
         self.request(popup.surface, SURFACE_COMMIT, ptr::null(), &mut commit);
      }

      Some(popup)
   }

   /// Repositions an existing xdg_popup without destroying its Wayland
   /// surface. xdg_popup.reposition was added in xdg_wm_base version 3.
   fn reposition_popup(&self, popup: &mut Popup, panel: Panel, scale: f32) -> bool {
      if self.wm_base_version < 3 || popup.done || !popup.configured {
         return false;
      }
      let Some(positioner) = self.create_positioner(panel, scale) else {
         return false;
      };

      // An earlier configure must be acknowledged before asking for another.
      if let Some(serial) = popup.configure_serial.take() {
         unsafe {
            let mut ack = [u64::from(serial)];
            self.request(
               popup.xdg_surface,
               XDG_SURFACE_ACK_CONFIGURE,
               ptr::null(),
               &mut ack,
            );
         }
      }

      let token = NEXT_REPOSITION_TOKEN.fetch_add(1, Ordering::Relaxed).max(1);
      unsafe {
         let mut args = [positioner as u64, u64::from(token)];
         self.request(popup.popup, XDG_POPUP_REPOSITION, ptr::null(), &mut args);
         self.destroy_request(positioner, XDG_POSITIONER_DESTROY);
      }

      popup.requested = panel;
      popup.configured = false;
      popup.configure_serial = None;
      popup.render_nudges = 0;
      popup.region_hash = 0;
      popup.material_hash = 0;
      true
   }

   fn ensure_buffer(&mut self, popup: &mut Popup) -> bool {
      let width = (popup.actual_width.max(1) as f32 * popup.buffer_scale).ceil() as u32;
      let height = (popup.actual_height.max(1) as f32 * popup.buffer_scale).ceil() as u32;
      if popup
         .buffer
         .as_ref()
         .is_some_and(|buf| buf.width == width && buf.height == height)
      {
         return true;
      }
      if let Some(old) = popup.buffer.take() {
         self.retire_buffer(old);
      }
      let len = match (width as usize)
         .checked_mul(height as usize)
         .and_then(|n| n.checked_mul(4))
      {
         Some(len) if len > 0 && len <= 64 * 1024 * 1024 => len,
         _ => return false,
      };
      let mut template = b"/tmp/sunbird-glass-XXXXXX\0".to_vec();
      let fd = unsafe { libc::mkstemp(template.as_mut_ptr().cast()) };
      if fd < 0 {
         return false;
      }
      unsafe { libc::unlink(template.as_ptr().cast()) };
      if unsafe { libc::ftruncate(fd, len as libc::off_t) } != 0 {
         unsafe { libc::close(fd) };
         return false;
      }
      let data = unsafe {
         libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
         )
      };
      if data == libc::MAP_FAILED {
         unsafe { libc::close(fd) };
         return false;
      }
      let stride = width.saturating_mul(4);
      let mut pool_args = [0_u64, fd as u64, len as u64];
      let pool =
         unsafe { self.request(self.shm, SHM_CREATE_POOL, self.api.shm_pool, &mut pool_args) };
      unsafe { libc::close(fd) };
      if pool.is_null() {
         unsafe { libc::munmap(data, len) };
         return false;
      }
      let mut buffer_args = [
         0_u64,
         0,
         width as u64,
         height as u64,
         stride as u64,
         u64::from(WL_SHM_FORMAT_ARGB8888),
      ];
      let buffer = unsafe {
         self.request(
            pool,
            SHM_POOL_CREATE_BUFFER,
            self.api.buffer,
            &mut buffer_args,
         )
      };
      unsafe {
         let mut destroy_pool_args = [0_u64];
         marshal(
            self.api,
            pool,
            SHM_POOL_DESTROY,
            ptr::null(),
            MARSHAL_DESTROY,
            &mut destroy_pool_args,
         );
      }
      if buffer.is_null() {
         unsafe { libc::munmap(data, len) };
         return false;
      }
      let mut result = Box::new(Buffer {
         proxy: buffer,
         data: data.cast(),
         len,
         width,
         height,
         released: true,
      });
      let result_ptr = (&mut *result) as *mut Buffer;
      unsafe {
         (self.api.add_listener)(
            buffer,
            (&raw const BUFFER_LISTENER).cast(),
            result_ptr.cast(),
         );
      }
      popup.buffer = Some(result);
      true
   }

   fn retire_buffer(&mut self, buffer: Box<Buffer>) {
      self.retired_buffers.push(buffer);
   }

   fn collect_retired_buffers(&mut self) {
      let api = self.api;
      let retired = std::mem::take(&mut self.retired_buffers);
      let mut pending = Vec::new();
      for buffer in retired {
         if buffer.released {
            unsafe {
               if !buffer.proxy.is_null() {
                  let mut args = [0_u64];
                  marshal(
                     api,
                     buffer.proxy,
                     BUFFER_DESTROY,
                     ptr::null(),
                     MARSHAL_DESTROY,
                     &mut args,
                  );
               }
               if !buffer.data.is_null() {
                  libc::munmap(buffer.data.cast(), buffer.len);
               }
            }
         } else {
            pending.push(buffer);
         }
      }
      self.retired_buffers = pending;
   }

   fn set_blur_region(&self, popup: &Popup, panel: Panel, holes: &[Rect]) -> bool {
      if popup.blur_object.is_null() {
         return false;
      }
      let mut region_args = [0_u64];
      let region = unsafe {
         self.request(
            self.compositor,
            COMPOSITOR_CREATE_REGION,
            self.api.region,
            &mut region_args,
         )
      };
      if region.is_null() {
         return false;
      }

      let width = popup.actual_width.max(1);
      let height = popup.actual_height.max(1);
      let radii = panel.radii.map(|radius| radius / popup.scale);
      for y in 0..height {
         let yy = y as f32 + 0.5;
         let top_left = corner_inset(radii[0], yy);
         let bottom_left = corner_inset(radii[3], height as f32 - yy);
         let top_right = corner_inset(radii[1], yy);
         let bottom_right = corner_inset(radii[2], height as f32 - yy);
         let left = top_left.max(bottom_left).ceil() as i32;
         let right = (width as f32 - top_right.max(bottom_right)).floor() as i32;
         if right > left {
            let mut add = [left as u64, y as u64, (right - left) as u64, 1];
            unsafe { self.request(region, REGION_ADD, ptr::null(), &mut add) };
         }
      }

      for hole in holes {
         let x = (hole.x / popup.scale - popup.actual_x as f32).floor() as i32;
         let y = (hole.y / popup.scale - popup.actual_y as f32).floor() as i32;
         let w = (hole.width / popup.scale).ceil() as i32;
         let h = (hole.height / popup.scale).ceil() as i32;
         let x0 = x.max(0);
         let y0 = y.max(0);
         let x1 = (x + w).min(width);
         let y1 = (y + h).min(height);
         if x1 > x0 && y1 > y0 {
            let mut subtract = [x0 as u64, y0 as u64, (x1 - x0) as u64, (y1 - y0) as u64];
            unsafe { self.request(region, REGION_SUBTRACT, ptr::null(), &mut subtract) };
         }
      }

      unsafe {
         let opcode = if popup.blur_is_kde {
            KDE_BLUR_SET_REGION
         } else {
            EXT_EFFECT_SET_REGION
         };
         let mut region_args = [region as u64];
         self.request(popup.blur_object, opcode, ptr::null(), &mut region_args);
         if popup.blur_is_kde {
            let mut commit = [0_u64];
            self.request(popup.blur_object, KDE_BLUR_COMMIT, ptr::null(), &mut commit);
         }
         self.destroy_request(region, REGION_DESTROY);
      }
      true
   }

   fn update_popup(&mut self, popup: &mut Popup, panel: Panel, frame: &Frame) {
      let holes = glass_wayland::cutouts(frame, panel);
      let region_hash = hash_geometry(panel, &holes);
      if let Some(serial) = popup.configure_serial.take() {
         unsafe {
            let mut ack = [u64::from(serial)];
            self.request(
               popup.xdg_surface,
               XDG_SURFACE_ACK_CONFIGURE,
               ptr::null(),
               &mut ack,
            );
            let mut geometry = [
               0_u64,
               0,
               popup.actual_width.max(1) as u64,
               popup.actual_height.max(1) as u64,
            ];
            self.request(
               popup.xdg_surface,
               XDG_SURFACE_SET_WINDOW_GEOMETRY,
               ptr::null(),
               &mut geometry,
            );
         }
         popup.configured = true;
      }
      if !popup.configured {
         return;
      }

      if popup.region_hash != region_hash {
         if !self.set_blur_region(popup, panel, &holes) {
            return;
         }
         popup.region_hash = region_hash;
      }

      if !self.ensure_buffer(popup) {
         return;
      }
      let Some(buffer) = popup.buffer.as_mut() else {
         return;
      };
      if !buffer.released {
         return;
      }
      let material_hash = hash_material(panel, &holes);
      if popup.material_hash == material_hash {
         return;
      }

      draw_material(
         buffer,
         panel,
         popup.actual_x,
         popup.actual_y,
         popup.scale,
         popup.buffer_scale,
         &holes,
      );
      buffer.released = false;
      unsafe {
         let mut attach = [buffer.proxy as u64, 0, 0];
         self.request(popup.surface, SURFACE_ATTACH, ptr::null(), &mut attach);
         // wl_surface.set_buffer_scale uses the popup's integer buffer scale,
         // which can differ from the fractional scale of the parent window.
         let logical_width = (buffer.width as f32 / popup.buffer_scale).ceil() as u64;
         let logical_height = (buffer.height as f32 / popup.buffer_scale).ceil() as u64;
         let mut damage = [0_u64, 0, logical_width, logical_height];
         self.request(popup.surface, SURFACE_DAMAGE, ptr::null(), &mut damage);
         let mut commit = [0_u64];
         self.request(popup.surface, SURFACE_COMMIT, ptr::null(), &mut commit);
      }
      popup.material_hash = material_hash;
   }

   fn destroy_popup(&mut self, mut popup: Box<Popup>) {
      unsafe {
         if !popup.surface.is_null() && !popup.popup.is_null() && popup.material_hash != 0 {
            let mut detach = [0_u64, 0, 0];
            self.request(popup.surface, SURFACE_ATTACH, ptr::null(), &mut detach);
            let mut commit = [0_u64];
            self.request(popup.surface, SURFACE_COMMIT, ptr::null(), &mut commit);
         }
         if !popup.blur_object.is_null() {
            if popup.blur_is_kde {
               let mut unset = [popup.surface as u64];
               self.request(
                  self.blur_manager,
                  KDE_MANAGER_UNSET,
                  ptr::null(),
                  &mut unset,
               );
               self.destroy_request(popup.blur_object, KDE_BLUR_RELEASE);
            } else {
               self.destroy_request(popup.blur_object, EXT_EFFECT_DESTROY);
            }
         }
         self.destroy_request(popup.positioner, XDG_POSITIONER_DESTROY);
         self.destroy_request(popup.popup, XDG_POPUP_DESTROY);
         self.destroy_request(popup.xdg_surface, XDG_SURFACE_DESTROY);
         self.destroy_request(popup.surface, SURFACE_DESTROY);
         if let Some(buffer) = popup.buffer.take() {
            self.retire_buffer(buffer);
         }
      }
   }

   fn present(&mut self, frame: Frame) -> Vec<Panel> {
      self.bind_globals();
      self.collect_retired_buffers();
      if !self.ready() {
         let old = std::mem::take(&mut self.popups);
         for popup in old.into_iter().rev() {
            self.destroy_popup(popup);
         }
         return Vec::new();
      }

      const MAX_GLASS_PANELS: usize = 12;
      if frame.panels.len() > MAX_GLASS_PANELS {
         // Fail closed rather than clearing the source fill for a panel that
         // has no matching compositor surface.
         let old = std::mem::take(&mut self.popups);
         for popup in old.into_iter().rev() {
            self.destroy_popup(popup);
         }
         return Vec::new();
      }
      let panels = frame.panels.clone();
      let parent_surface = glass_wayland::parent_surface();
      let scale = if parent_surface.is_null() {
         1.0
      } else {
         crate::shortcuts::linux::surface_scale(parent_surface.addr()).clamp(1.0, 4.0)
      };

      // Keep surfaces whose selector identity is still present. Reposition
      // only the panel whose bounds changed; never tear down unrelated panels.
      self.reconcile_popups(&panels, scale);

      let mut popups = std::mem::take(&mut self.popups);
      for popup in &mut popups {
         if let Some(panel) = panels.iter().copied().find(|panel| {
            same_panel_identity(popup.requested, *panel) && popup.requested.order == panel.order
         }) {
            self.update_popup(popup, panel, &frame);
         }
      }
      self.popups = popups;
      unsafe { (self.api.flush)(self.display) };

      // Readiness is per panel. A newly opened profile or channel must not
      // make already-configured glass surfaces turn opaque while it settles.
      let mut ready_panels = Vec::with_capacity(panels.len());
      for panel in panels.iter().copied() {
         let Some(popup) = self.popups.iter().find(|popup| {
            same_panel_identity(popup.requested, panel) && popup.requested.order == panel.order
         }) else {
            continue;
         };
         let holes = glass_wayland::cutouts(&frame, panel);
         let region_hash = hash_geometry(panel, &holes);
         if popup.configured
            && !popup.done
            && !popup.blur_object.is_null()
            && popup.buffer.is_some()
            && popup.region_hash == region_hash
            && popup.material_hash == hash_material(panel, &holes)
         {
            ready_panels.push(panel);
         }
      }

      if ready_panels.len() != panels.len() && !panels.is_empty() {
         // The configure event and wl_buffer.release arrive on our private
         // queue. Chain a few compositor-paced frames to dispatch them even
         // when Discord is otherwise idle, but never run a permanent loop.
         let mut request_next = false;
         for popup in &mut self.popups {
            if !popup.done && popup.render_nudges < 8 {
               popup.render_nudges += 1;
               request_next = true;
            }
         }
         if request_next {
            crate::os::Os::frame_again();
         }
      }
      ready_panels
   }

   fn reconcile_popups(&mut self, panels: &[Panel], scale: f32) {
      let mut old = std::mem::take(&mut self.popups);
      let mut next = Vec::with_capacity(panels.len());

      for panel in panels.iter().copied() {
         if let Some(index) = matching_popup_index(&old, panel) {
            let mut popup = old.remove(index);
            let same_scale = (popup.scale - scale).abs() <= 0.01;
            let same_rect = same_panel_rect(popup.requested, panel);
            let reusable = !popup.done
               && same_scale
               && (same_rect || self.reposition_popup(&mut popup, panel, scale));
            if reusable {
               popup.requested = panel;
               next.push(popup);
            } else {
               self.destroy_popup(popup);
               if let Some(popup) = self.create_popup(panel, scale) {
                  next.push(popup);
               }
            }
         } else if let Some(popup) = self.create_popup(panel, scale) {
            next.push(popup);
         }
      }

      for popup in old.into_iter().rev() {
         self.destroy_popup(popup);
      }
      self.popups = next;
   }
}

fn same_panel_identity(a: Panel, b: Panel) -> bool {
   a.window == b.window && a.identity == b.identity
}

fn matching_popup_index(popups: &[Box<Popup>], panel: Panel) -> Option<usize> {
   popups
      .iter()
      .position(|popup| {
         same_panel_identity(popup.requested, panel) && same_panel_rect(popup.requested, panel)
      })
      .or_else(|| {
         popups.iter().position(|popup| {
            same_panel_identity(popup.requested, panel) && popup.requested.order == panel.order
         })
      })
      .or_else(|| {
         let mut matches = popups
            .iter()
            .enumerate()
            .filter(|(_, popup)| same_panel_identity(popup.requested, panel));
         let index = matches.next()?.0;
         matches.next().is_none().then_some(index)
      })
}

fn same_panel_rect(a: Panel, b: Panel) -> bool {
   a.window == b.window
      && (a.bounds.x - b.bounds.x).abs() < 0.5
      && (a.bounds.y - b.bounds.y).abs() < 0.5
      && (a.bounds.width - b.bounds.width).abs() < 0.5
      && (a.bounds.height - b.bounds.height).abs() < 0.5
}

fn corner_inset(radius: f32, from_edge: f32) -> f32 {
   if radius <= 0.0 || from_edge >= radius {
      return 0.0;
   }
   let d = radius - from_edge;
   (radius - (radius * radius - d * d).max(0.0).sqrt()).max(0.0)
}

fn hash_geometry(panel: Panel, holes: &[Rect]) -> u64 {
   let mut hash = 0xCBF29CE484222325_u64;
   let mut add = |value: u32| {
      hash ^= u64::from(value);
      hash = hash.wrapping_mul(0x100000001B3);
   };
   for value in [
      panel.bounds.x,
      panel.bounds.y,
      panel.bounds.width,
      panel.bounds.height,
      panel.blur_radius,
      panel.tint[0],
      panel.tint[1],
      panel.tint[2],
      panel.tint[3],
      panel.radii[0],
      panel.radii[1],
      panel.radii[2],
      panel.radii[3],
   ] {
      add(value.to_bits());
   }
   for rect in holes {
      for value in [rect.x, rect.y, rect.width, rect.height] {
         add(value.to_bits());
      }
   }
   hash
}

fn hash_material(panel: Panel, holes: &[Rect]) -> u64 {
   let region_hash = hash_geometry(panel, holes);
   region_hash
      ^ panel.blur_radius.to_bits() as u64
      ^ panel.tint.iter().fold(0_u64, |h, value| {
         h.rotate_left(7) ^ u64::from(value.to_bits())
      })
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
   let h = (h * 360.0).rem_euclid(360.0) / 60.0;
   let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
   let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
   let (r, g, b) = if h < 1.0 {
      (c, x, 0.0)
   } else if h < 2.0 {
      (x, c, 0.0)
   } else if h < 3.0 {
      (0.0, c, x)
   } else if h < 4.0 {
      (0.0, x, c)
   } else if h < 5.0 {
      (x, 0.0, c)
   } else {
      (c, 0.0, x)
   };
   let m = l - c * 0.5;
   [r + m, g + m, b + m]
}

fn draw_material(
   buffer: &mut Buffer,
   panel: Panel,
   origin_x: i32,
   origin_y: i32,
   scale: f32,
   buffer_scale: f32,
   holes: &[Rect],
) {
   let width = buffer.width as usize;
   let height = buffer.height as usize;
   if width
      .checked_mul(height)
      .is_none_or(|len| len.saturating_mul(4) > buffer.len)
   {
      return;
   }
   let base = hsl_to_rgb(panel.tint[0], panel.tint[1], panel.tint[2]);
   let alpha = panel.tint[3].clamp(0.04, 0.55);
   let radii = panel.radii.map(|r| r / scale);
   let logical_width = width as f32 / buffer_scale;
   let logical_height = height as f32 / buffer_scale;
   // Rasterize the foreground cut-outs once. Testing hundreds of glyph
   // rectangles for every material pixel is needlessly expensive.
   let mut hole_mask = vec![0_u8; width * height];
   for rect in holes {
      let x0 = ((rect.x / scale - origin_x as f32) * buffer_scale)
         .floor()
         .clamp(0.0, width as f32) as usize;
      let y0 = ((rect.y / scale - origin_y as f32) * buffer_scale)
         .floor()
         .clamp(0.0, height as f32) as usize;
      let x1 = (((rect.x + rect.width) / scale - origin_x as f32) * buffer_scale)
         .ceil()
         .clamp(0.0, width as f32) as usize;
      let y1 = (((rect.y + rect.height) / scale - origin_y as f32) * buffer_scale)
         .ceil()
         .clamp(0.0, height as f32) as usize;
      for row in y0..y1 {
         hole_mask[row * width + x0..row * width + x1].fill(1);
      }
   }
   let pixels =
      unsafe { std::slice::from_raw_parts_mut(buffer.data.cast::<u32>(), width * height) };
   for py in 0..height {
      let y = (py as f32 + 0.5) / buffer_scale;
      for px in 0..width {
         let x = (px as f32 + 0.5) / buffer_scale;
         let index = py * width + px;
         if inside_rounded_rect(x, y, logical_width, logical_height, radii) && hole_mask[index] == 0
         {
            // Directional top-left sheen and a restrained lower-edge shadow.
            let diagonal =
               (1.0 - (x / logical_width * 0.62 + y / logical_height * 0.70)).clamp(0.0, 1.0);
            let edge = x.min(y).min(logical_width - x).min(logical_height - y);
            let rim = (1.35 - edge).clamp(0.0, 1.0) * 0.26;
            let sheen = diagonal * 0.12 + rim;
            let darken = (y / logical_height * 0.05).clamp(0.0, 0.05);
            let a = (alpha + sheen * 0.4).clamp(0.0, 0.8);
            let rgb = [
               (base[0] * (1.0 - darken) + sheen).clamp(0.0, 1.0),
               (base[1] * (1.0 - darken) + sheen).clamp(0.0, 1.0),
               (base[2] * (1.0 - darken) + sheen).clamp(0.0, 1.0),
            ];
            let aa = (a * 255.0).round() as u32;
            let rr = (rgb[0] * a * 255.0).round() as u32;
            let gg = (rgb[1] * a * 255.0).round() as u32;
            let bb = (rgb[2] * a * 255.0).round() as u32;
            pixels[index] = (aa << 24) | (rr << 16) | (gg << 8) | bb;
         } else {
            pixels[index] = 0;
         }
      }
   }
}

fn inside_rounded_rect(x: f32, y: f32, width: f32, height: f32, r: [f32; 4]) -> bool {
   let (tl, tr, br, bl) = (r[0].max(0.0), r[1].max(0.0), r[2].max(0.0), r[3].max(0.0));
   let corner = |cx: f32, cy: f32, radius: f32| {
      if radius <= 0.0 {
         true
      } else {
         let dx = x - cx;
         let dy = y - cy;
         dx * dx + dy * dy <= radius * radius
      }
   };
   if x < tl && y < tl {
      return corner(tl, tl, tl);
   }
   if x > width - tr && y < tr {
      return corner(width - tr, tr, tr);
   }
   if x > width - br && y > height - br {
      return corner(width - br, height - br, br);
   }
   if x < bl && y > height - bl {
      return corner(bl, height - bl, bl);
   }
   true
}

pub fn present(frame: Frame) -> Vec<Panel> {
   let parent = glass_wayland::parent_xdg_surface();
   if parent.is_null() {
      return Vec::new();
   }
   STATE.with_borrow_mut(|state| {
      if state.is_none() {
         *state = State::new();
      }
      state
         .as_mut()
         .map_or_else(Vec::new, |state| state.present(frame))
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn popup_matching_reuses_the_same_selector_when_geometry_moves() {
      let original = Panel {
         window:      7,
         order:       3,
         identity:    99,
         bounds:      Rect {
            x:      10.0,
            y:      10.0,
            width:  200.0,
            height: 100.0,
         },
         radii:       [12.0; 4],
         blur_radius: 18.0,
         tint:        [0.67, 0.20, 0.15, 0.15],
      };
      let moved = Panel {
         bounds: Rect {
            x:      18.0,
            y:      12.0,
            width:  220.0,
            height: 110.0,
         },
         ..original
      };
      let unrelated = Panel {
         identity: 100,
         ..original
      };
      let popups = vec![Box::new(Popup::new(original, 1.0))];

      assert_eq!(matching_popup_index(&popups, moved), Some(0));
      assert_eq!(matching_popup_index(&popups, unrelated), None);
   }

   #[test]
   fn hsl_mocha_base_is_dark() {
      let rgb = hsl_to_rgb(0.67, 0.2, 0.15);
      assert!(rgb.iter().all(|value| *value >= 0.0 && *value <= 1.0));
      assert!(rgb[0] < 0.25 && rgb[1] < 0.25 && rgb[2] < 0.35);
   }

   #[test]
   fn rounded_rect_keeps_center_and_cuts_corner() {
      assert!(inside_rounded_rect(10.0, 10.0, 100.0, 80.0, [18.0; 4]));
      assert!(!inside_rounded_rect(0.5, 0.5, 100.0, 80.0, [18.0; 4]));
   }

   #[test]
   fn material_is_visible_around_sharp_foreground_cutouts() {
      let mut pixels = [0_u32; 32 * 24];
      let mut buffer = Buffer {
         proxy:    ptr::null_mut(),
         data:     pixels.as_mut_ptr().cast(),
         len:      pixels.len() * size_of::<u32>(),
         width:    32,
         height:   24,
         released: true,
      };
      let panel = Panel {
         window:      1,
         order:       1,
         identity:    1,
         bounds:      Rect {
            x:      0.0,
            y:      0.0,
            width:  32.0,
            height: 24.0,
         },
         radii:       [6.0; 4],
         blur_radius: 18.0,
         tint:        [0.67, 0.20, 0.15, 0.15],
      };
      let holes = [Rect {
         x:      12.0,
         y:      8.0,
         width:  6.0,
         height: 6.0,
      }];

      draw_material(&mut buffer, panel, 0, 0, 1.0, 1.0, &holes);

      assert_ne!(
         pixels[6 * 32 + 8],
         0,
         "glass material should fill the panel"
      );
      assert_eq!(
         pixels[10 * 32 + 14],
         0,
         "foreground must remain transparent"
      );
      assert_eq!(pixels[0], 0, "rounded panel corners must stay transparent");
   }
}
