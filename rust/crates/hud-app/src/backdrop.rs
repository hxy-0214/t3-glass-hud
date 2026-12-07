#![allow(non_snake_case)]
//! Native Windows 11 `Windows.UI.Composition` real-time desktop frosted glass (`HostBackdropBrush`)
//! + premultiplied DXGI swap-chain foreground visual + Windows 10 Acrylic fallback
//! + Win32 1-bit `HRGN` with >= 2.5 DIP outer transparent margin.

use std::ffi::c_void;
use std::ptr;

use hud_core::geometry::{corner_geometry, squircle_corners, CornerGeometry};
use windows_core::{implement, interface, IInspectable, Interface, Result, GUID, HSTRING, PCSTR, PCWSTR};
use windows_numerics::Vector2;
use windows::Foundation::PropertyValue;
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBrush, CompositionEffectSourceParameter, CompositionPath, CompositionPathGeometry,
    Compositor, ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory1, ID2D1Geometry, ID2D1PathGeometry, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL,
    D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWCP_DONOTROUND,
    DWMWA_BORDER_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::Graphics::Gdi::{CreatePolygonRgn, SetWindowRgn, ALTERNATE, HRGN};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::WinRT::Composition::{
    ICompositorDesktopInterop, ICompositorInterop,
};
use windows::Win32::UI::Controls::MARGINS;

// Direct2D / Composition effect interop GUIDs (identical to host/T3GlassHud.cs)
const CLSID_D2D1_GAUSSIANBLUR: GUID = GUID::from_u128(0x1feb6d69_2fe6_4ac9_8c58_1d7f93e7a6a5);
const CLSID_D2D1_SATURATION: GUID = GUID::from_u128(0x5cb2d9cf_327d_459f_a0ce_40c0b2086bf7);
const CLSID_D2D1_FLOOD: GUID = GUID::from_u128(0x61c23c20_ae69_4d8e_94cf_50078df638f2);
const CLSID_D2D1_ARITHMETICCOMPOSITE: GUID = GUID::from_u128(0xfc151437_049a_4784_a24a_f1c4daf20987);

#[interface("2FC57384-A068-44D7-A331-30982FCF7177")]
unsafe trait IGraphicsEffectD2D1Interop: windows_core::IUnknown {
    fn GetEffectId(&self, id: *mut GUID) -> windows::core::HRESULT;
    fn GetNamedPropertyMapping(
        &self,
        name: PCWSTR,
        index: *mut u32,
        mapping: *mut u32,
    ) -> windows::core::HRESULT;
    fn GetPropertyCount(&self, count: *mut u32) -> windows::core::HRESULT;
    fn GetProperty(&self, index: u32, value: *mut *mut c_void) -> windows::core::HRESULT;
    fn GetSource(&self, index: u32, source: *mut *mut c_void) -> windows::core::HRESULT;
    fn GetSourceCount(&self, count: *mut u32) -> windows::core::HRESULT;
}

#[interface("0657AF73-53FD-47CF-84FF-C8492D2A80A3")]
unsafe trait IGeometrySource2DInterop: windows_core::IUnknown {
    fn GetGeometry(&self, value: *mut *mut c_void) -> windows::core::HRESULT;
    fn TryGetGeometryUsingFactory(
        &self,
        factory: *mut c_void,
        value: *mut *mut c_void,
    ) -> windows::core::HRESULT;
}

enum EffectProp {
    Float(f32),
    UInt(u32),
    Bool(bool),
    FloatVec(Vec<f32>),
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GlassEffect {
    name: HSTRING,
    id: GUID,
    props: Vec<EffectProp>,
    sources: Vec<IGraphicsEffectSource>,
}

impl IGraphicsEffectSource_Impl for GlassEffect_Impl {}

impl IGraphicsEffect_Impl for GlassEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }
    fn SetName(&self, _name: &HSTRING) -> Result<()> {
        Ok(())
    }
}

#[allow(unsafe_op_in_unsafe_fn)]
impl IGraphicsEffectD2D1Interop_Impl for GlassEffect_Impl {
    unsafe fn GetEffectId(&self, id: *mut GUID) -> windows::core::HRESULT {
        *id = self.id;
        windows::core::HRESULT(0)
    }
    unsafe fn GetNamedPropertyMapping(
        &self,
        _name: PCWSTR,
        index: *mut u32,
        mapping: *mut u32,
    ) -> windows::core::HRESULT {
        *index = 0;
        *mapping = 0;
        windows::core::HRESULT(0x8007_0057u32 as i32)
    }
    unsafe fn GetPropertyCount(&self, count: *mut u32) -> windows::core::HRESULT {
        *count = self.props.len() as u32;
        windows::core::HRESULT(0)
    }
    unsafe fn GetProperty(&self, index: u32, value: *mut *mut c_void) -> windows::core::HRESULT {
        let Some(prop) = self.props.get(index as usize) else {
            *value = ptr::null_mut();
            return windows::core::HRESULT(0x8007_0057u32 as i32);
        };
        let boxed: Result<IInspectable> = match prop {
            EffectProp::Float(v) => PropertyValue::CreateSingle(*v),
            EffectProp::UInt(v) => PropertyValue::CreateUInt32(*v),
            EffectProp::Bool(v) => PropertyValue::CreateBoolean(*v),
            EffectProp::FloatVec(v) => PropertyValue::CreateSingleArray(v),
        };
        match boxed {
            Ok(insp) => {
                *value = insp.into_raw();
                windows::core::HRESULT(0)
            }
            Err(e) => {
                *value = ptr::null_mut();
                e.code()
            }
        }
    }
    unsafe fn GetSource(&self, index: u32, source: *mut *mut c_void) -> windows::core::HRESULT {
        let Some(src) = self.sources.get(index as usize) else {
            *source = ptr::null_mut();
            return windows::core::HRESULT(0x8007_0057u32 as i32);
        };
        *source = src.clone().into_raw();
        windows::core::HRESULT(0)
    }
    unsafe fn GetSourceCount(&self, count: *mut u32) -> windows::core::HRESULT {
        *count = self.sources.len() as u32;
        windows::core::HRESULT(0)
    }
}

#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GlassPathSource {
    geometry: ID2D1Geometry,
}

impl IGeometrySource2D_Impl for GlassPathSource_Impl {}

#[allow(unsafe_op_in_unsafe_fn)]
impl IGeometrySource2DInterop_Impl for GlassPathSource_Impl {
    unsafe fn GetGeometry(&self, value: *mut *mut c_void) -> windows::core::HRESULT {
        *value = self.geometry.clone().into_raw();
        windows::core::HRESULT(0)
    }
    unsafe fn TryGetGeometryUsingFactory(
        &self,
        _factory: *mut c_void,
        value: *mut *mut c_void,
    ) -> windows::core::HRESULT {
        *value = self.geometry.clone().into_raw();
        windows::core::HRESULT(0)
    }
}

/// Builds an exact `ID2D1PathGeometry` for the G2 continuous squircle contour.
pub fn build_squircle_path(
    factory: &ID2D1Factory1,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
    smoothing: f64,
) -> Result<(ID2D1PathGeometry, CornerGeometry)> {
    let g = corner_geometry(width, height, radius, smoothing);
    let corners = squircle_corners(x, y, width, height, g);
    let path = unsafe { factory.CreatePathGeometry()? };
    let sink = unsafe { path.Open()? };
    unsafe {
        sink.BeginFigure(
            Vector2 {
                X: corners[0].start.x,
                Y: corners[0].start.y,
            },
            D2D1_FIGURE_BEGIN_FILLED,
        );
        for c in &corners {
            sink.AddLine(Vector2 {
                X: c.start.x,
                Y: c.start.y,
            });
            if c.has_shoulder {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 {
                        X: c.ctrl1.x,
                        Y: c.ctrl1.y,
                    },
                    point2: Vector2 {
                        X: c.ctrl2.x,
                        Y: c.ctrl2.y,
                    },
                    point3: Vector2 {
                        X: c.arc_start.x,
                        Y: c.arc_start.y,
                    },
                });
            }
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: Vector2 {
                    X: c.arc_end.x,
                    Y: c.arc_end.y,
                },
                size: D2D_SIZE_F {
                    width: g.r as f32,
                    height: g.r as f32,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            if c.has_shoulder {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 {
                        X: c.ctrl3.x,
                        Y: c.ctrl3.y,
                    },
                    point2: Vector2 {
                        X: c.ctrl4.x,
                        Y: c.ctrl4.y,
                    },
                    point3: Vector2 {
                        X: c.end.x,
                        Y: c.end.y,
                    },
                });
            }
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
    }
    Ok((path.into(), g))
}

pub fn host_backdrop_supported() -> bool {
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "CurrentBuildNumber\0".encode_utf16().collect();
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        return s.trim().parse::<u32>().is_ok_and(|b| b >= 22000);
    }
    false
}

#[repr(C)]
struct DispatcherQueueOptions {
    dw_size: u32,
    thread_type: i32,
    apartment_type: i32,
}

type CreateDispatcherQueueControllerFn =
    unsafe extern "system" fn(DispatcherQueueOptions, *mut *mut c_void) -> i32;

fn ensure_dispatcher_queue() -> Result<*mut c_void> {
    unsafe {
        let dll = LoadLibraryA(PCSTR(b"CoreMessaging.dll\0".as_ptr()))?;
        let sym = GetProcAddress(dll, PCSTR(b"CreateDispatcherQueueController\0".as_ptr()))
            .ok_or_else(|| windows::core::Error::from_win32())?;
        let func: CreateDispatcherQueueControllerFn = std::mem::transmute(sym);
        let opts = DispatcherQueueOptions {
            dw_size: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            thread_type: 2, // DQTYPE_THREAD_CURRENT
            apartment_type: 0,
        };
        let mut ctrl = ptr::null_mut();
        let hr = func(opts, &mut ctrl);
        if hr < 0 {
            return Err(windows::core::Error::from(windows::core::HRESULT(hr)));
        }
        Ok(ctrl)
    }
}

pub struct GlassBackdrop {
    #[allow(dead_code)]
    pub supports_host_backdrop: bool,
    _dispatcher: *mut c_void,
    compositor: Option<Compositor>,
    _target: Option<DesktopWindowTarget>,
    _root: Option<ContainerVisual>,
    glass_visual: Option<SpriteVisual>,
    fg_visual: Option<SpriteVisual>,
    clip_geom: Option<CompositionPathGeometry>,
}

impl GlassBackdrop {
    pub fn attach(
        hwnd: HWND,
        d2d_factory: &ID2D1Factory1,
        swap_chain: &IDXGISwapChain1,
        canvas_px_w: f32,
        canvas_px_h: f32,
    ) -> Result<Self> {
        unsafe {
            let no_trans: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &no_trans as *const _ as *const _,
                4,
            );
            let corner = DWMWCP_DONOTROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                4,
            );
            let border_none: u32 = 0xFFFF_FFFE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border_none as *const _ as *const _,
                4,
            );
        }

        let supports = host_backdrop_supported();
        if !supports {
            apply_win10_acrylic(hwnd);
            return Ok(Self {
                supports_host_backdrop: false,
                _dispatcher: ptr::null_mut(),
                compositor: None,
                _target: None,
                _root: None,
                glass_visual: None,
                fg_visual: None,
                clip_geom: None,
            });
        }

        unsafe {
            let enabled: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &enabled as *const _ as *const _,
                4,
            );
        }
        let dispatcher = ensure_dispatcher_queue()?;
        let compositor = Compositor::new()?;
        let desktop_interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let root = compositor.CreateContainerVisual()?;
        root.SetSize(Vector2::new(canvas_px_w, canvas_px_h))?;
        let clip_geom = compositor.CreatePathGeometry()?;

        // Layer 1: Real-time frosted desktop backdrop clipped directly to G2 squircle
        // (Attach separate CompositionGeometricClip instances sharing clip_geom to each SpriteVisual
        //  so HostBackdropBrush never hits Win11 ContainerVisual.SetClip quirks.)
        let glass = compositor.CreateSpriteVisual()?;
        glass.SetSize(Vector2::new(canvas_px_w, canvas_px_h))?;
        let glass_clip = compositor.CreateGeometricClipWithGeometry(&clip_geom)?;
        glass.SetClip(&glass_clip)?;
        glass.SetBrush(&create_frosted_brush(&compositor)?)?;

        // Layer 2: Premultiplied DXGI swap-chain visual (D3D11 edge glow + D2D/DirectWrite gauges)
        let fg = compositor.CreateSpriteVisual()?;
        fg.SetSize(Vector2::new(canvas_px_w, canvas_px_h))?;
        let fg_clip = compositor.CreateGeometricClipWithGeometry(&clip_geom)?;
        fg.SetClip(&fg_clip)?;
        let surface_interop: ICompositorInterop = compositor.cast()?;
        let surface = unsafe { surface_interop.CreateCompositionSurfaceForSwapChain(swap_chain)? };
        let fg_brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        fg.SetBrush(&fg_brush)?;

        let children = root.Children()?;
        children.InsertAtBottom(&glass)?;
        children.InsertAtTop(&fg)?;
        target.SetRoot(&root)?;

        // Seed initial 54 DIP circle clip
        let (init_path, _) = build_squircle_path(d2d_factory, 2.0, 2.0, 54.0, 54.0, 27.0, 0.0)?;
        let src: IGeometrySource2D = GlassPathSource {
            geometry: init_path.cast()?,
        }
        .into();
        clip_geom.SetPath(&CompositionPath::Create(&src)?)?;

        Ok(Self {
            supports_host_backdrop: true,
            _dispatcher: dispatcher,
            compositor: Some(compositor),
            _target: Some(target),
            _root: Some(root),
            glass_visual: Some(glass),
            fg_visual: Some(fg),
            clip_geom: Some(clip_geom),
        })
    }

    /// Updates both the Composition backdrop G2 squircle clip (in physical pixels)
    /// and the Win32 1-bit hit `HRGN` (inflated by >= 2.5 DIP so anti-aliased edges are NEVER clipped).
    pub fn update_clip(
        &self,
        hwnd: HWND,
        d2d_factory: &ID2D1Factory1,
        x_dip: f64,
        y_dip: f64,
        w_dip: f64,
        h_dip: f64,
        radius_dip: f64,
        smoothing: f64,
        dpi_scale: f64,
    ) {
        if let Some(ref clip_geom) = self.clip_geom {
            if let Ok((path, _)) = build_squircle_path(
                d2d_factory,
                x_dip * dpi_scale,
                y_dip * dpi_scale,
                w_dip * dpi_scale,
                h_dip * dpi_scale,
                radius_dip * dpi_scale,
                smoothing,
            ) {
                if let Ok(geom) = path.cast::<ID2D1Geometry>() {
                    let src: IGeometrySource2D = GlassPathSource { geometry: geom }.into();
                    if let Ok(cp) = CompositionPath::Create(&src) {
                        let _ = clip_geom.SetPath(&cp);
                    }
                }
            }
        }
        if let Some(ref glass) = self.glass_visual {
            let _ = glass;
        }
        if let Some(ref fg) = self.fg_visual {
            let _ = fg;
        }
        // Build Win32 HRGN inflated by 2.5 DIP outward (AGENTS.md redline #1: >= 2 DIP transparent margin)
        let pad = 2.5;
        let rx = (x_dip - pad).max(0.0) * dpi_scale;
        let ry = (y_dip - pad).max(0.0) * dpi_scale;
        let rw = (w_dip + 2.0 * pad) * dpi_scale;
        let rh = (h_dip + 2.0 * pad) * dpi_scale;
        let rr = ((radius_dip + pad) * dpi_scale).min(rw.min(rh) * 0.5);
        let pts = sample_rounded_polygon(rx, ry, rw, rh, rr, 64);
        unsafe {
            let rgn: HRGN = CreatePolygonRgn(&pts, ALTERNATE);
            if !rgn.is_invalid() {
                let _ = SetWindowRgn(hwnd, Some(rgn), false);
            }
        }
    }

    pub fn commit(&self) {
        let _ = &self.compositor;
    }
}

fn create_frosted_brush(compositor: &Compositor) -> Result<CompositionBrush> {
    let desktop_param: IGraphicsEffectSource =
        CompositionEffectSourceParameter::Create(&HSTRING::from("Desktop"))?.cast()?;
    let blur: IGraphicsEffectSource = GlassEffect {
        name: HSTRING::from("Blur"),
        id: CLSID_D2D1_GAUSSIANBLUR,
        props: vec![
            EffectProp::Float(28.0),
            EffectProp::UInt(0),
            EffectProp::UInt(1),
        ],
        sources: vec![desktop_param],
    }
    .into();
    let sat: IGraphicsEffectSource = GlassEffect {
        name: HSTRING::from("Saturation"),
        id: CLSID_D2D1_SATURATION,
        props: vec![EffectProp::Float(1.45)],
        sources: vec![blur],
    }
    .into();
    let tint: IGraphicsEffectSource = GlassEffect {
        name: HSTRING::from("Tint"),
        id: CLSID_D2D1_FLOOD,
        props: vec![EffectProp::FloatVec(vec![0.10, 0.14, 0.20, 1.0])],
        sources: vec![],
    }
    .into();
    let glass: IGraphicsEffect = GlassEffect {
        name: HSTRING::from("Glass"),
        id: CLSID_D2D1_ARITHMETICCOMPOSITE,
        props: vec![
            EffectProp::FloatVec(vec![0.0, 0.73, 0.27, 0.0]),
            EffectProp::Bool(true),
        ],
        sources: vec![sat, tint],
    }
    .into();
    let factory = compositor.CreateEffectFactory(&glass)?;
    let brush = factory.CreateBrush()?;
    brush.SetSourceParameter(
        &HSTRING::from("Desktop"),
        &compositor.CreateHostBackdropBrush()?,
    )?;
    brush.cast()
}

fn sample_rounded_polygon(x: f64, y: f64, w: f64, h: f64, r: f64, steps: usize) -> Vec<POINT> {
    let per_corner = (steps / 4).max(8);
    let mut pts = Vec::with_capacity(per_corner * 4);
    let centers = [
        (x + w - r, y + r, -std::f64::consts::FRAC_PI_2, 0.0),
        (x + w - r, y + h - r, 0.0, std::f64::consts::FRAC_PI_2),
        (x + r, y + h - r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI),
        (x + r, y + r, std::f64::consts::PI, 1.5 * std::f64::consts::PI),
    ];
    for (cx, cy, a0, a1) in centers {
        for i in 0..per_corner {
            let t = i as f64 / (per_corner - 1) as f64;
            let a = a0 + (a1 - a0) * t;
            pts.push(POINT {
                x: (cx + r * a.cos()).round() as i32,
                y: (cy + r * a.sin()).round() as i32,
            });
        }
    }
    pts
}

#[repr(C)]
struct AccentPolicy {
    accent_state: i32,
    accent_flags: i32,
    gradient_color: u32,
    animation_id: i32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attribute: i32,
    data: *mut c_void,
    size_of_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

fn apply_win10_acrylic(hwnd: HWND) {
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            4,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        if let Ok(user32) = LoadLibraryA(PCSTR(b"user32.dll\0".as_ptr())) {
            if let Some(sym) =
                GetProcAddress(user32, PCSTR(b"SetWindowCompositionAttribute\0".as_ptr()))
            {
                let func: SetWindowCompositionAttributeFn = std::mem::transmute(sym);
                let mut policy = AccentPolicy {
                    accent_state: 4, // ACCENT_ENABLE_ACRYLICBLURBEHIND
                    accent_flags: 0,
                    gradient_color: 0x1824_1C16,
                    animation_id: 0,
                };
                let mut data = WindowCompositionAttribData {
                    attribute: 19, // WCA_ACCENT_POLICY
                    data: (&mut policy as *mut AccentPolicy) as *mut c_void,
                    size_of_data: std::mem::size_of::<AccentPolicy>(),
                };
                let _ = func(hwnd, &mut data);
            }
        }
    }
}
