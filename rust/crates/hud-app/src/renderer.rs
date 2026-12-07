//! Hardware-accelerated D3D11 HLSL + Direct2D + DirectWrite HUD renderer.
//! 1:1 visual parity with v1.11.1 Liquid Glass specification (`web/index.html`, `web/styles.css`, `web/app.js`):
//! exact G2 continuous squircle clip + `#rim-bevel`/`#rim-specular`, orbiting & breathing edge waves,
//! exact orbital context ring proportions, mixed-weight DirectWrite layouts, MonotoneX sparkline,
//! 6-state synchronized gradients, independent low-quota orange-red warning, and zero-reallocation morph.

use std::f32::consts::PI;
use std::ptr;

use hud_core::geometry::{monotone_sparkline, MorphPose};
use hud_core::state::{
    is_low_weekly_quota, resolve_palette, ActivityState, AtmosphereState, Rgba, LOW_QUOTA_BAR,
};
use hud_telemetry::HudSnapshot;
use windows::core::{Interface, Result, PCSTR, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1,
    ID2D1LinearGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SDK_VERSION, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_METRICS, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::backdrop::build_squircle_path;

pub const MARGIN_DIP: f64 = 2.0;
pub const PANEL_W_DIP: f64 = 352.0;
pub const PANEL_H_DIP: f64 = 188.0;
pub const CANVAS_W_DIP: f64 = PANEL_W_DIP + MARGIN_DIP * 2.0;
pub const CANVAS_H_DIP: f64 = PANEL_H_DIP + MARGIN_DIP * 2.0;

const EDGE_HLSL: &str = include_str!("edge_shader.hlsl");

#[repr(C)]
#[derive(Clone, Copy)]
struct EdgeUniforms {
    canvas_and_clip_xy: [f32; 4],
    clip_wh_rad_smooth: [f32; 4],
    phases: [f32; 4],
    weights: [f32; 4],
    caustic_params: [f32; 4],
    col_crest: [f32; 4],
    col_bank: [f32; 4],
    col_wake: [f32; 4],
    col_valley: [f32; 4],
    col_echo: [f32; 4],
    col_caustic_a: [f32; 4],
    col_caustic_b: [f32; 4],
    col_caustic_c: [f32; 4],
}

pub struct HudRenderer {
    pub d2d_factory: ID2D1Factory1,
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    pub swap_chain: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuf: ID3D11Buffer,
    blend: ID3D11BlendState,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    d2d_target: ID2D1Bitmap1,
    ui_cache: ID2D1Bitmap1,
    ui_cache_key: (u64, i32, i32, bool),
    dwrite: IDWriteFactory,
    fmt_pct_base: IDWriteTextFormat,
    fmt_model: IDWriteTextFormat,
    fmt_tag: IDWriteTextFormat,
    fmt_tps: IDWriteTextFormat,
    fmt_unit: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_pill: IDWriteTextFormat,
    fmt_ctx_base: IDWriteTextFormat,
    fmt_throughput_base: IDWriteTextFormat,
    fmt_quota_name: IDWriteTextFormat,
    fmt_quota_val: IDWriteTextFormat,
    round_stroke: ID2D1StrokeStyle,
    pub dpi_scale: f32,
    pub px_w: u32,
    pub px_h: u32,
    spark_bounds: Option<(f64, f64)>,
}

impl HudRenderer {
    pub fn new(dpi_scale: f32) -> Result<Self> {
        let px_w = (CANVAS_W_DIP * dpi_scale as f64).round() as u32;
        let px_h = (CANVAS_H_DIP * dpi_scale as f64).round() as u32;

        let mut device = None;
        let mut ctx = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
        }
        let d3d_device = device.unwrap();
        let d3d_ctx = ctx.unwrap();
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let adapter = unsafe { dxgi_device.GetAdapter()? };
        let dxgi_factory: IDXGIFactory2 = unsafe { adapter.GetParent()? };

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: px_w,
            Height: px_h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain = unsafe {
            dxgi_factory.CreateSwapChainForComposition(&d3d_device, &sc_desc, None)?
        };
        let back_buf: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0)? };
        let mut rtv = None;
        unsafe {
            d3d_device.CreateRenderTargetView(&back_buf, None, Some(&mut rtv))?;
        }
        let rtv = rtv.unwrap();

        let vs_blob = compile_hlsl(EDGE_HLSL, "vs_main\0", "vs_5_0\0")?;
        let ps_blob = compile_hlsl(EDGE_HLSL, "ps_main\0", "ps_5_0\0")?;
        let mut vs = None;
        let mut ps = None;
        unsafe {
            d3d_device.CreateVertexShader(&vs_blob, None, Some(&mut vs))?;
            d3d_device.CreatePixelShader(&ps_blob, None, Some(&mut ps))?;
        }
        let vs = vs.unwrap();
        let ps = ps.unwrap();

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<EdgeUniforms>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuf = None;
        unsafe {
            d3d_device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;
        }
        let cbuf = cbuf.unwrap();

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        unsafe {
            d3d_device.CreateBlendState(&blend_desc, Some(&mut blend))?;
        }
        let blend = blend.unwrap();

        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device)? };
        let d2d_ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        let surface: IDXGISurface = back_buf.cast()?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * dpi_scale,
            dpiY: 96.0 * dpi_scale,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let d2d_target = unsafe { d2d_ctx.CreateBitmapFromDxgiSurface(&surface, Some(&bmp_props))? };
        let cache_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * dpi_scale,
            dpiY: 96.0 * dpi_scale,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let ui_cache = unsafe {
            d2d_ctx.CreateBitmap(
                windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: px_w,
                    height: px_h,
                },
                None,
                0,
                &cache_props,
            )?
        };
        unsafe {
            d2d_ctx.SetTarget(&d2d_target);
            d2d_ctx.SetDpi(96.0 * dpi_scale, 96.0 * dpi_scale);
        }

        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let fmt_pct_base = make_text_fmt(
            &dwrite,
            13.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_model = make_text_fmt(
            &dwrite,
            11.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        unsafe {
            if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt_model) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = fmt_model.SetTrimming(&trim, &sign);
            }
        }
        let fmt_tag = make_text_fmt(
            &dwrite,
            8.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_tps = make_text_fmt(
            &dwrite,
            21.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        )?;
        let fmt_unit = make_text_fmt(
            &dwrite,
            10.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        )?;
        let fmt_badge = make_text_fmt(
            &dwrite,
            8.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        )?;
        let fmt_pill = make_text_fmt(
            &dwrite,
            9.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_ctx_base = make_text_fmt(
            &dwrite,
            10.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_throughput_base = make_text_fmt(
            &dwrite,
            9.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_quota_name = make_text_fmt(
            &dwrite,
            10.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;
        let fmt_quota_val = make_text_fmt(
            &dwrite,
            11.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        )?;

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            ..Default::default()
        };
        let round_stroke =
            unsafe { ID2D1Factory::CreateStrokeStyle(&d2d_factory, &stroke_props, None)? };

        Ok(Self {
            d2d_factory,
            d3d_device,
            d3d_ctx,
            swap_chain,
            rtv,
            vs,
            ps,
            cbuf,
            blend,
            _d2d_device: d2d_device,
            d2d_ctx,
            d2d_target,
            ui_cache,
            ui_cache_key: (u64::MAX, -1, -1, false),
            dwrite,
            fmt_pct_base,
            fmt_model,
            fmt_tag,
            fmt_tps,
            fmt_unit,
            fmt_badge,
            fmt_pill,
            fmt_ctx_base,
            fmt_throughput_base,
            fmt_quota_name,
            fmt_quota_val,
            round_stroke,
            dpi_scale,
            px_w,
            px_h,
            spark_bounds: None,
        })
    }

    /// Renders one complete HUD frame into the fixed swap chain and presents.
    pub fn render_frame(
        &mut self,
        snap: &HudSnapshot,
        pose: MorphPose,
        expanding: bool,
        orbit_phase: f32,
        breath_phase: f32,
        present: bool,
    ) -> Result<()> {
        let clip_x = MARGIN_DIP + (PANEL_W_DIP - pose.width);
        let clip_y = MARGIN_DIP + (PANEL_H_DIP - pose.height);
        let usage = snap.used_pct_x10.unwrap_or(0) as f32 / 10.0;
        let pal = resolve_palette(snap.atmosphere, usage, snap.warn_usage_pct as f32);
        let spread = smoothstep_f32(pose.py as f32);

        // Pass 1: Clear + Full-quad D3D11 HLSL Liquid Glass Body, Sheen, Caustic, Frost Grain & Edge Waves
        let uniforms = EdgeUniforms {
            canvas_and_clip_xy: [
                CANVAS_W_DIP as f32,
                CANVAS_H_DIP as f32,
                clip_x as f32,
                clip_y as f32,
            ],
            clip_wh_rad_smooth: [
                pose.width as f32,
                pose.height as f32,
                pose.radius as f32,
                pose.smoothing as f32,
            ],
            phases: [orbit_phase, breath_phase, spread, pal.motion.depth],
            weights: [
                pal.motion.peak,
                pal.motion.valleys[0],
                pal.motion.valleys[1],
                pal.motion.echo,
            ],
            caustic_params: [
                pal.motion.caustic,
                if pal.motion.lap_ms > 0.0 { 1.0 } else { 0.0 },
                self.dpi_scale,
                0.0,
            ],
            col_crest: rgba_arr(pal.edge[0]),
            col_bank: rgba_arr(pal.edge[1]),
            col_wake: rgba_arr(pal.edge[2]),
            col_valley: rgba_arr(pal.edge[3]),
            col_echo: rgba_arr(pal.edge[4]),
            col_caustic_a: rgba_arr(pal.caustic[0]),
            col_caustic_b: rgba_arr(pal.caustic[1]),
            col_caustic_c: rgba_arr(pal.caustic[2]),
        };

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_ctx
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            ptr::copy_nonoverlapping(&uniforms, mapped.pData as *mut EdgeUniforms, 1);
            self.d3d_ctx.Unmap(&self.cbuf, 0);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.px_w as f32,
                Height: self.px_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.d3d_ctx
                .ClearRenderTargetView(&self.rtv, &[0.0, 0.0, 0.0, 0.0]);
            self.d3d_ctx
                .OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            self.d3d_ctx.OMSetBlendState(&self.blend, None, 0xFFFF_FFFF);
            self.d3d_ctx.RSSetViewports(Some(&[vp]));
            self.d3d_ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.d3d_ctx.VSSetShader(&self.vs, None);
            self.d3d_ctx.PSSetShader(&self.ps, None);
            self.d3d_ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.d3d_ctx.Draw(3, 0);
        }

        // Pass 2: Cached Direct2D + DirectWrite UI & Exact G2 Specular Rim Layer
        let cache_key = (
            snap.seq,
            (pose.width * 100.0) as i32,
            (pose.height * 100.0) as i32,
            expanding,
        );
        if cache_key != self.ui_cache_key {
            self.ui_cache_key = cache_key;
            self.rebuild_ui_cache(snap, pose, expanding, clip_x, clip_y, usage, &pal)?;
        }

        unsafe {
            self.d2d_ctx.SetTarget(&self.d2d_target);
            self.d2d_ctx.BeginDraw();
            let dst_rect = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: CANVAS_W_DIP as f32,
                bottom: CANVAS_H_DIP as f32,
            };
            ID2D1RenderTarget::DrawBitmap(
                &self.d2d_ctx,
                &self.ui_cache,
                Some(&dst_rect),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            let _ = self.d2d_ctx.EndDraw(None, None);
        }

        if present {
            unsafe {
                let _ = self
                    .swap_chain
                    .Present(0, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0));
            }
        }
        Ok(())
    }

    /// Exports the current backbuffer (verifying premultiplied alpha invariants and compositing over
    /// a reference frosted dark glass surface #1d2634) to a PNG file via Windows WIC.
    pub fn save_backbuffer_png(&self, out_path: &std::path::Path) -> Result<()> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
            IWICImagingFactory, WICBitmapEncoderNoCache,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        const GENERIC_WRITE_ACCESS: u32 = 0x4000_0000;

        let back: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { back.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging = None;
        unsafe {
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut staging))?
        };
        let staging = staging.unwrap();
        unsafe { self.d3d_ctx.CopyResource(&staging, &back) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.d3d_ctx
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?
        };
        let stride = mapped.RowPitch;
        let buf_len = (stride * desc.Height) as usize;
        let pixels =
            unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, buf_len).to_vec() };
        unsafe { self.d3d_ctx.Unmap(&staging, 0) };

        let mut premul_violations = 0usize;
        let mut out_bgra = vec![0u8; (desc.Width * desc.Height * 4) as usize];
        for y in 0..desc.Height as usize {
            let src_row =
                &pixels[y * stride as usize..y * stride as usize + (desc.Width as usize) * 4];
            let dst_row =
                &mut out_bgra[y * (desc.Width as usize) * 4..(y + 1) * (desc.Width as usize) * 4];
            for x in 0..desc.Width as usize {
                let sb_u = src_row[x * 4];
                let sg_u = src_row[x * 4 + 1];
                let sr_u = src_row[x * 4 + 2];
                let sa_u = src_row[x * 4 + 3];
                if sb_u > sa_u || sg_u > sa_u || sr_u > sa_u {
                    premul_violations += 1;
                }
                let sb = sb_u as f32 / 255.0;
                let sg = sg_u as f32 / 255.0;
                let sr = sr_u as f32 / 255.0;
                let sa = sa_u as f32 / 255.0;
                let inv = 1.0 - sa;
                // Reference dark frosted desktop backdrop (#1d2634) inside panel, dark slate (#0d1117) outside
                let (bg_r, bg_g, bg_b) = if sa_u > 0 {
                    (0x1d as f32 / 255.0, 0x26 as f32 / 255.0, 0x34 as f32 / 255.0)
                } else {
                    (0x0d as f32 / 255.0, 0x11 as f32 / 255.0, 0x17 as f32 / 255.0)
                };
                let b = (sb + bg_b * inv).clamp(0.0, 1.0);
                let g = (sg + bg_g * inv).clamp(0.0, 1.0);
                let r = (sr + bg_r * inv).clamp(0.0, 1.0);
                dst_row[x * 4] = (b * 255.0).round() as u8;
                dst_row[x * 4 + 1] = (g * 255.0).round() as u8;
                dst_row[x * 4 + 2] = (r * 255.0).round() as u8;
                dst_row[x * 4 + 3] = 255;
            }
        }
        eprintln!(
            "Screenshot backbuffer check: {}x{}, premul_violations={premul_violations}",
            desc.Width, desc.Height
        );

        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        let stream = unsafe { wic.CreateStream()? };
        let wpath: Vec<u16> = out_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe { stream.InitializeFromFilename(PCWSTR(wpath.as_ptr()), GENERIC_WRITE_ACCESS)? };
        let encoder = unsafe { wic.CreateEncoder(&GUID_ContainerFormatPng, ptr::null())? };
        unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache)? };
        let mut frame = None;
        unsafe { encoder.CreateNewFrame(&mut frame, ptr::null_mut())? };
        let frame = frame.unwrap();
        unsafe {
            frame.Initialize(None)?;
            frame.SetSize(desc.Width, desc.Height)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(desc.Height, desc.Width * 4, &out_bgra)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }

    fn rebuild_ui_cache(
        &mut self,
        snap: &HudSnapshot,
        pose: MorphPose,
        expanding: bool,
        clip_x: f64,
        clip_y: f64,
        usage: f32,
        pal: &hud_core::state::StatePalette,
    ) -> Result<()> {
        let (clip_path, _) = build_squircle_path(
            &self.d2d_factory,
            clip_x,
            clip_y,
            pose.width,
            pose.height,
            pose.radius,
            pose.smoothing,
        )?;
        let px = pose.px as f32;
        let py = pose.py as f32;
        let orbit_opacity =
            (1.0 - smoothstep_f32(px / 0.24)).max(smoothstep_f32((py - 0.20) / 0.20));
        let mid_dots = if expanding {
            smoothstep_f32((py - 0.16) / 0.18) * (1.0 - smoothstep_f32((py - 0.44) / 0.16))
        } else {
            0.0
        };
        let primary_reveal = smoothstep_f32((py - 0.45) / 0.38);
        let secondary_reveal = smoothstep_f32((py - 0.64) / 0.34);

        unsafe {
            self.d2d_ctx.SetTarget(&self.ui_cache);
            self.d2d_ctx.BeginDraw();
            self.d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            let mut layer_params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F {
                    left: clip_x as f32,
                    top: clip_y as f32,
                    right: (clip_x + pose.width) as f32,
                    bottom: (clip_y + pose.height) as f32,
                },
                geometricMask: std::mem::ManuallyDrop::new(Some(clip_path.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            self.d2d_ctx.PushLayer(&layer_params, None);
            std::mem::ManuallyDrop::drop(&mut layer_params.geometricMask);
            std::mem::ManuallyDrop::drop(&mut layer_params.opacityBrush);

            let shadow_brush = solid(&self.d2d_ctx, Rgba::hex(0x040a12, 0.56))?;

            // 1. Orbital Context Ring + Center % (1:1 web/styles.css:68-97)
            if orbit_opacity > 0.01 {
                let scale = 1.0 + 1.36 * py;
                let orb_x = clip_x as f32 + 5.0 + 13.0 * px;
                let orb_y = clip_y as f32 + 5.0 + 7.0 * py;
                let size = 44.0 * scale;
                let cx = orb_x + size * 0.5;
                let cy = orb_y + size * 0.5;
                let r = 20.5 * scale; // Exact SVG r=20.5 * scale (48.38 DIP expanded)

                let groove_brush =
                    solid(&self.d2d_ctx, Rgba::hex(0x0f141c, 0.18 * orbit_opacity))?;
                let rail_brush = solid(&self.d2d_ctx, Rgba::hex(0xffffff, 0.13 * orbit_opacity))?;
                let ellipse = D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: r,
                    radiusY: r,
                };
                self.d2d_ctx
                    .DrawEllipse(&ellipse, &groove_brush, 3.6 * scale, None);
                self.d2d_ctx
                    .DrawEllipse(&ellipse, &rail_brush, 2.6 * scale, None);

                let frac = (usage / 100.0).clamp(0.0, 1.0);
                if frac > 0.002 {
                    let sweep = (frac * 2.0 * PI).min(2.0 * PI - 0.004);
                    let start_a = -PI * 0.5;
                    let end_a = start_a + sweep;
                    let sx = cx + r * start_a.cos();
                    let sy = cy + r * start_a.sin();
                    let ex = cx + r * end_a.cos();
                    let ey = cy + r * end_a.sin();

                    let arc_path = self.d2d_factory.CreatePathGeometry()?;
                    let sink = arc_path.Open()?;
                    sink.BeginFigure(Vector2 { X: sx, Y: sy }, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: Vector2 { X: ex, Y: ey },
                        size: D2D_SIZE_F { width: r, height: r },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: if sweep > PI {
                            D2D1_ARC_SIZE_LARGE
                        } else {
                            D2D1_ARC_SIZE_SMALL
                        },
                    });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    sink.Close()?;

                    let sw = (2.6 + 1.15 * py) * scale; // Exact 8.85 DIP expanded!
                    // Subtle arc drop-shadow glow
                    let arc_glow =
                        solid(&self.d2d_ctx, pal.arc[2].with_alpha(0.18 * orbit_opacity))?;
                    self.d2d_ctx.DrawGeometry(
                        &arc_path,
                        &arc_glow,
                        sw + 2.8 * scale.sqrt(),
                        Some(&self.round_stroke),
                    );

                    // Exact diagonal gradient (0,0) -> (1,1) matching <linearGradient id="arc-grad">
                    let arc_grad = make_linear_grad(
                        &self.d2d_ctx,
                        Vector2 { X: orb_x, Y: orb_y },
                        Vector2 {
                            X: orb_x + size,
                            Y: orb_y + size,
                        },
                        &[
                            (0.0, pal.arc[0].with_alpha(orbit_opacity)),
                            (0.48, pal.arc[1].with_alpha(orbit_opacity)),
                            (1.0, pal.arc[2].with_alpha(orbit_opacity)),
                        ],
                    )?;
                    self.d2d_ctx
                        .DrawGeometry(&arc_path, &arc_grad, sw, Some(&self.round_stroke));

                    // Exact glowing tip halo (r=4.0*scale, alpha=0.22) + core dot (r=1.55*scale)
                    let halo_outer =
                        solid(&self.d2d_ctx, pal.arc[2].with_alpha(0.12 * orbit_opacity))?;
                    let halo_inner =
                        solid(&self.d2d_ctx, pal.arc[2].with_alpha(0.22 * orbit_opacity))?;
                    let dot = solid(&self.d2d_ctx, pal.arc[0].with_alpha(orbit_opacity))?;
                    let tip = Vector2 { X: ex, Y: ey };
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: tip,
                            radiusX: 4.8 * scale,
                            radiusY: 4.8 * scale,
                        },
                        &halo_outer,
                    );
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: tip,
                            radiusX: 3.4 * scale,
                            radiusY: 3.4 * scale,
                        },
                        &halo_inner,
                    );
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: tip,
                            radiusX: 1.55 * scale,
                            radiusY: 1.55 * scale,
                        },
                        &dot,
                    );
                }

                let pct_txt = match snap.used_pct_x10 {
                    Some(v) => format!("{}%", (v + 5) / 10),
                    None => "—".into(),
                };
                let pct_size = (13.0 - 1.6 * py) * scale; // 13.0 collapsed -> 26.904 expanded
                let pct_w = encode_utf16(&pct_txt);
                let pct_layout =
                    self.dwrite
                        .CreateTextLayout(&pct_w, &self.fmt_pct_base, size, size)?;
                pct_layout.SetFontSize(
                    pct_size,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: pct_w.len() as u32,
                    },
                )?;
                let pct_shadow =
                    solid(&self.d2d_ctx, Rgba::hex(0x000000, 0.55 * orbit_opacity))?;
                let pct_ink = solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.96 * orbit_opacity))?;
                self.d2d_ctx.DrawTextLayout(
                    Vector2 {
                        X: orb_x,
                        Y: orb_y + 1.0,
                    },
                    &pct_layout,
                    &pct_shadow,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                self.d2d_ctx.DrawTextLayout(
                    Vector2 { X: orb_x, Y: orb_y },
                    &pct_layout,
                    &pct_ink,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }

            // 2. Mid-morph 3-dot indicator
            if mid_dots > 0.01 {
                let dcx = clip_x as f32 + 0.70 * pose.width as f32;
                let dcy = clip_y as f32 + 0.50 * pose.height as f32;
                let dot_brush = solid(&self.d2d_ctx, Rgba::hex(0xe0f2fe, 0.85 * mid_dots))?;
                for i in -1..=1 {
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 {
                                X: dcx + (i as f32) * 9.5,
                                Y: dcy,
                            },
                            radiusX: 2.25,
                            radiusY: 2.25,
                        },
                        &dot_brush,
                    );
                }
            }

            // 3. Expanded Details
            if primary_reveal > 0.01 {
                let base_x = clip_x as f32;
                let base_y = clip_y as f32;
                let col_shift = -118.0 * (1.0 - px);
                let div_x = base_x + 140.0 + col_shift;

                // Floating vertical divider (x=140, inset 18px top/bottom, dual-end fade)
                let vdiv = make_linear_grad(
                    &self.d2d_ctx,
                    Vector2 {
                        X: div_x,
                        Y: base_y + 18.0,
                    },
                    Vector2 {
                        X: div_x,
                        Y: base_y + 170.0,
                    },
                    &[
                        (0.0, Rgba::hex(0xffffff, 0.0)),
                        (0.22, Rgba::hex(0xffffff, 0.13 * primary_reveal)),
                        (0.78, Rgba::hex(0xffffff, 0.13 * primary_reveal)),
                        (1.0, Rgba::hex(0xffffff, 0.0)),
                    ],
                )?;
                self.d2d_ctx.DrawLine(
                    Vector2 {
                        X: div_x,
                        Y: base_y + 18.0,
                    },
                    Vector2 {
                        X: div_x,
                        Y: base_y + 170.0,
                    },
                    &vdiv,
                    1.0,
                    None,
                );

                // Left context column (secondary reveal — exact 13.5 Bold / 10.5 Normal mixed layout)
                if secondary_reveal > 0.01 {
                    let y_off = 3.0 * (1.0 - secondary_reveal);
                    let used_s = fmt_k(snap.used_tokens);
                    let sep_s = " / ";
                    let lim_s = fmt_k(snap.max_tokens);
                    let full_s = format!("{used_s}{sep_s}{lim_s}");
                    let full_w = encode_utf16(&full_s);
                    let used_len = encode_utf16(&used_s).len() as u32;
                    let sep_len = encode_utf16(sep_s).len() as u32;
                    let lim_len = encode_utf16(&lim_s).len() as u32;

                    let ctx_layout = self.dwrite.CreateTextLayout(
                        &full_w,
                        &self.fmt_ctx_base,
                        132.0,
                        18.0,
                    )?;
                    let ink_sec =
                        solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.96 * secondary_reveal))?;
                    let muted_sec =
                        solid(&self.d2d_ctx, Rgba::hex(0xe7eff9, 0.83 * secondary_reveal))?;
                    let label_sec =
                        solid(&self.d2d_ctx, Rgba::hex(0xe2e8f0, 0.86 * secondary_reveal))?;

                    let r_used = DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: used_len,
                    };
                    let r_sep = DWRITE_TEXT_RANGE {
                        startPosition: used_len,
                        length: sep_len,
                    };
                    let r_lim = DWRITE_TEXT_RANGE {
                        startPosition: used_len + sep_len,
                        length: lim_len,
                    };
                    ctx_layout.SetFontSize(13.5, r_used)?;
                    ctx_layout.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, r_used)?;

                    // Shadow pass first (before per-run color overrides)
                    let ctx_y = base_y + 125.0 + y_off;
                    let sh_sec =
                        solid(&self.d2d_ctx, Rgba::hex(0x040a12, 0.55 * secondary_reveal))?;
                    self.d2d_ctx.DrawTextLayout(
                        Vector2 {
                            X: base_x + 4.0,
                            Y: ctx_y + 1.0,
                        },
                        &ctx_layout,
                        &sh_sec,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );

                    ctx_layout.SetDrawingEffect(&ink_sec, r_used)?;
                    ctx_layout.SetDrawingEffect(&muted_sec, r_sep)?;
                    ctx_layout.SetDrawingEffect(&label_sec, r_lim)?;
                    self.d2d_ctx.DrawTextLayout(
                        Vector2 {
                            X: base_x + 4.0,
                            Y: ctx_y,
                        },
                        &ctx_layout,
                        &label_sec,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );

                    // Left cache/remaining capsule pill (104 DIP wide, 0.5px border + 0.5px top white inner highlight)
                    let pill_txt = if let Some(cp) = snap.cached_pct_x10.filter(|&c| c > 0) {
                        Some(format!("缓存 {}%", (cp + 5) / 10))
                    } else if let (Some(u), Some(m)) = (snap.used_tokens, snap.max_tokens) {
                        (m > u).then(|| format!("剩余 {}", fmt_k(Some(m - u))))
                    } else {
                        None
                    };
                    if let Some(pt) = pill_txt {
                        let py0 = base_y + 148.0 + y_off;
                        let py1 = py0 + 18.0;
                        let pill_rect = D2D_RECT_F {
                            left: base_x + 18.0,
                            top: py0,
                            right: base_x + 122.0,
                            bottom: py1,
                        };
                        draw_glass_capsule(&self.d2d_ctx, pill_rect, 9.0, secondary_reveal)?;
                        let pill_ink =
                            solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.94 * secondary_reveal))?;
                        draw_text(&self.d2d_ctx, &pt, &self.fmt_pill, pill_rect, &pill_ink);
                    }
                }

                // Right top: speed-well (x = 140..352, padding 10px 12px 7px -> rx = 152, rw = 188)
                let rx = base_x + 152.0 + col_shift;
                let rw = 188.0;
                let y_pri = 3.0 * (1.0 - primary_reveal);
                let ink = solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.96 * primary_reveal))?;
                let label = solid(&self.d2d_ctx, Rgba::hex(0xe2e8f0, 0.86 * primary_reveal))?;
                let muted = solid(&self.d2d_ctx, Rgba::hex(0xe7eff9, 0.83 * primary_reveal))?;
                let sh_pri = solid(&self.d2d_ctx, Rgba::hex(0x040a12, 0.56 * primary_reveal))?;

                // Top-right effort capsule (measured exact width + 13 DIP padding)
                let effort_reserve = if let Some(ref eff) = snap.effort {
                    let eff_w_u16 = encode_utf16(eff);
                    let eff_layout =
                        self.dwrite
                            .CreateTextLayout(&eff_w_u16, &self.fmt_tag, 90.0, 14.0)?;
                    let mut m = DWRITE_TEXT_METRICS::default();
                    eff_layout.GetMetrics(&mut m)?;
                    let ew = (m.width + 13.0).clamp(26.0, 64.0);
                    let er = D2D_RECT_F {
                        left: rx + rw - ew,
                        top: base_y + 10.0 + y_pri,
                        right: rx + rw,
                        bottom: base_y + 24.5 + y_pri,
                    };
                    draw_glass_capsule(&self.d2d_ctx, er, 7.25, primary_reveal)?;
                    let tag_ink =
                        solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.94 * primary_reveal))?;
                    draw_text(&self.d2d_ctx, eff, &self.fmt_tag, er, &tag_ink);
                    ew + 6.0
                } else {
                    0.0
                };

                // Model name
                let model_rect = D2D_RECT_F {
                    left: rx,
                    top: base_y + 9.5 + y_pri,
                    right: rx + rw - effort_reserve,
                    bottom: base_y + 25.0 + y_pri,
                };
                draw_text_shadowed(
                    &self.d2d_ctx,
                    &snap.model_display,
                    &self.fmt_model,
                    model_rect,
                    &ink,
                    &sh_pri,
                );

                // Rate row: measured 21px Bold number + baseline-aligned 10px tok/s + right status badge
                let tps_str = match snap.tok_per_sec_x10 {
                    Some(v) => format!("{:.1}", v as f64 / 10.0),
                    None => "—".into(),
                };
                let tps_w = encode_utf16(&tps_str);
                let tps_layout =
                    self.dwrite
                        .CreateTextLayout(&tps_w, &self.fmt_tps, 120.0, 28.0)?;
                let mut tps_metrics = DWRITE_TEXT_METRICS::default();
                tps_layout.GetMetrics(&mut tps_metrics)?;
                let mut tps_lm = [DWRITE_LINE_METRICS::default(); 1];
                let mut tps_lc = 0u32;
                let _ = tps_layout.GetLineMetrics(Some(&mut tps_lm), &mut tps_lc);
                let tps_y = base_y + 25.0 + y_pri;
                let tps_baseline = tps_y + tps_lm[0].baseline;

                self.d2d_ctx.DrawTextLayout(
                    Vector2 {
                        X: rx,
                        Y: tps_y + 1.0,
                    },
                    &tps_layout,
                    &sh_pri,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                self.d2d_ctx.DrawTextLayout(
                    Vector2 { X: rx, Y: tps_y },
                    &tps_layout,
                    &ink,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                let unit_w = encode_utf16("tok/s");
                let unit_layout =
                    self.dwrite
                        .CreateTextLayout(&unit_w, &self.fmt_unit, 48.0, 16.0)?;
                let mut unit_lm = [DWRITE_LINE_METRICS::default(); 1];
                let mut unit_lc = 0u32;
                let _ = unit_layout.GetLineMetrics(Some(&mut unit_lm), &mut unit_lc);
                let unit_x = rx + tps_metrics.width + 3.5;
                let unit_y = tps_baseline - unit_lm[0].baseline;
                self.d2d_ctx.DrawTextLayout(
                    Vector2 {
                        X: unit_x,
                        Y: unit_y,
                    },
                    &unit_layout,
                    &label,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                // Status badge + glowing state-colored dot (measured exact width)
                let badge_txt = if snap.is_live_rate {
                    "实时估算"
                } else if snap.is_generating && snap.activity_state == ActivityState::Reasoning {
                    "思考中"
                } else if snap.is_generating && snap.activity_state == ActivityState::Working {
                    "执行中"
                } else if snap.atmosphere == AtmosphereState::Warning {
                    "预警"
                } else if snap.atmosphere == AtmosphereState::Critical {
                    "临界"
                } else if snap.is_generating && snap.tok_per_sec_x10.is_none() {
                    "待上报"
                } else {
                    ""
                };
                if !badge_txt.is_empty() {
                    let b_u16 = encode_utf16(badge_txt);
                    let b_layout =
                        self.dwrite
                            .CreateTextLayout(&b_u16, &self.fmt_badge, 90.0, 16.0)?;
                    let mut bm = DWRITE_TEXT_METRICS::default();
                    b_layout.GetMetrics(&mut bm)?;
                    let mut blm = [DWRITE_LINE_METRICS::default(); 1];
                    let mut blc = 0u32;
                    let _ = b_layout.GetLineMetrics(Some(&mut blm), &mut blc);

                    let bx = rx + rw - bm.width;
                    let by = tps_baseline - blm[0].baseline;
                    let dot_x = bx - 6.5;
                    let dot_y = by + bm.height * 0.54;

                    let dot_glow =
                        solid(&self.d2d_ctx, pal.caustic[2].with_alpha(0.38 * primary_reveal))?;
                    let dot_mid =
                        solid(&self.d2d_ctx, pal.caustic[1].with_alpha(0.92 * primary_reveal))?;
                    let dot_core =
                        solid(&self.d2d_ctx, pal.caustic[0].with_alpha(primary_reveal))?;
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: dot_x, Y: dot_y },
                            radiusX: 5.0,
                            radiusY: 5.0,
                        },
                        &dot_glow,
                    );
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: dot_x, Y: dot_y },
                            radiusX: 2.5,
                            radiusY: 2.5,
                        },
                        &dot_mid,
                    );
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 {
                                X: dot_x - 0.5,
                                Y: dot_y - 0.5,
                            },
                            radiusX: 1.1,
                            radiusY: 1.1,
                        },
                        &dot_core,
                    );
                    self.d2d_ctx.DrawTextLayout(
                        Vector2 { X: bx, Y: by },
                        &b_layout,
                        &muted,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }

                // MonotoneX sparkline (y = 51..78, baseline dual-end faded)
                let sx0 = (rx + 1.0) as f64;
                let sx1 = (rx + rw - 1.0) as f64;
                let sy_top = (base_y + 52.0 + y_pri) as f64;
                let sy_bot = (base_y + 73.0 + y_pri) as f64;
                let base_y_line = (base_y + 73.5 + y_pri) as f32;

                let spark_base_grad = make_linear_grad(
                    &self.d2d_ctx,
                    Vector2 {
                        X: sx0 as f32,
                        Y: base_y_line,
                    },
                    Vector2 {
                        X: sx1 as f32,
                        Y: base_y_line,
                    },
                    &[
                        (0.0, Rgba::hex(0xffffff, 0.0)),
                        (0.12, Rgba::hex(0xffffff, 0.12 * primary_reveal)),
                        (0.88, Rgba::hex(0xffffff, 0.12 * primary_reveal)),
                        (1.0, Rgba::hex(0xffffff, 0.0)),
                    ],
                )?;
                self.d2d_ctx.DrawLine(
                    Vector2 {
                        X: sx0 as f32,
                        Y: base_y_line,
                    },
                    Vector2 {
                        X: sx1 as f32,
                        Y: base_y_line,
                    },
                    &spark_base_grad,
                    1.0,
                    None,
                );

                if let Some((segs, bounds)) = monotone_sparkline(
                    &snap.spark_history,
                    sx0,
                    sx1,
                    sy_top,
                    sy_bot,
                    self.spark_bounds,
                ) {
                    self.spark_bounds = Some(bounds);
                    let line_path = self.d2d_factory.CreatePathGeometry()?;
                    let lsink = line_path.Open()?;
                    lsink.BeginFigure(
                        Vector2 {
                            X: segs[0].p0.x,
                            Y: segs[0].p0.y,
                        },
                        D2D1_FIGURE_BEGIN_HOLLOW,
                    );
                    for s in &segs {
                        lsink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2 {
                                X: s.c1.x,
                                Y: s.c1.y,
                            },
                            point2: Vector2 {
                                X: s.c2.x,
                                Y: s.c2.y,
                            },
                            point3: Vector2 {
                                X: s.p3.x,
                                Y: s.p3.y,
                            },
                        });
                    }
                    lsink.EndFigure(D2D1_FIGURE_END_OPEN);
                    lsink.Close()?;

                    let area_path = self.d2d_factory.CreatePathGeometry()?;
                    let asink = area_path.Open()?;
                    asink.BeginFigure(
                        Vector2 {
                            X: segs[0].p0.x,
                            Y: segs[0].p0.y,
                        },
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    for s in &segs {
                        asink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2 {
                                X: s.c1.x,
                                Y: s.c1.y,
                            },
                            point2: Vector2 {
                                X: s.c2.x,
                                Y: s.c2.y,
                            },
                            point3: Vector2 {
                                X: s.p3.x,
                                Y: s.p3.y,
                            },
                        });
                    }
                    asink.AddLine(Vector2 {
                        X: sx1 as f32,
                        Y: base_y_line + 3.0,
                    });
                    asink.AddLine(Vector2 {
                        X: sx0 as f32,
                        Y: base_y_line + 3.0,
                    });
                    asink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    asink.Close()?;

                    // Exact web/index.html:144-148 3-stop vertical area fill
                    let fill_grad = make_linear_grad(
                        &self.d2d_ctx,
                        Vector2 {
                            X: sx0 as f32,
                            Y: sy_top as f32,
                        },
                        Vector2 {
                            X: sx0 as f32,
                            Y: base_y_line + 3.0,
                        },
                        &[
                            (0.0, pal.spark[2].with_alpha(0.30 * primary_reveal)),
                            (0.58, pal.spark[1].with_alpha(0.11 * primary_reveal)),
                            (1.0, pal.spark[0].with_alpha(0.0)),
                        ],
                    )?;
                    self.d2d_ctx.FillGeometry(&area_path, &fill_grad, None);

                    // Soft line glow + crisp 1.85 DIP 3-stop horizontal gradient stroke
                    let line_glow =
                        solid(&self.d2d_ctx, pal.spark[2].with_alpha(0.22 * primary_reveal))?;
                    self.d2d_ctx.DrawGeometry(
                        &line_path,
                        &line_glow,
                        4.2,
                        Some(&self.round_stroke),
                    );
                    let stroke_grad = make_linear_grad(
                        &self.d2d_ctx,
                        Vector2 {
                            X: sx0 as f32,
                            Y: sy_top as f32,
                        },
                        Vector2 {
                            X: sx1 as f32,
                            Y: sy_top as f32,
                        },
                        &[
                            (0.0, pal.spark[0].with_alpha(primary_reveal)),
                            (0.52, pal.spark[1].with_alpha(primary_reveal)),
                            (1.0, pal.spark[2].with_alpha(primary_reveal)),
                        ],
                    )?;
                    self.d2d_ctx.DrawGeometry(
                        &line_path,
                        &stroke_grad,
                        1.85,
                        Some(&self.round_stroke),
                    );

                    // Tip halo (r=4.2) + tip dot (r=2.1)
                    let tip = segs.last().unwrap().p3;
                    let tip_halo =
                        solid(&self.d2d_ctx, pal.spark[2].with_alpha(0.28 * primary_reveal))?;
                    let tip_dot = solid(&self.d2d_ctx, pal.spark[2].with_alpha(primary_reveal))?;
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: tip.x, Y: tip.y },
                            radiusX: 4.2,
                            radiusY: 4.2,
                        },
                        &tip_halo,
                    );
                    self.d2d_ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: tip.x, Y: tip.y },
                            radiusX: 2.1,
                            radiusY: 2.1,
                        },
                        &tip_dot,
                    );
                }

                // Peak / Avg / Total row (mixed Normal muted label + SemiBold values + dimmed dots)
                let p_val = fmt_rate_opt(snap.peak_tps_x10);
                let a_val = fmt_rate_opt(snap.avg_tps_x10);
                let t_val = fmt_k(snap.total_output_tokens);
                let parts = [
                    ("峰值 ", false, false),
                    (p_val.as_str(), true, false),
                    (" · ", false, true),
                    ("均速 ", false, false),
                    (a_val.as_str(), true, false),
                    (" · ", false, true),
                    ("累计 ", false, false),
                    (t_val.as_str(), true, false),
                ];
                let mut full_stats = String::new();
                let mut spans = Vec::with_capacity(parts.len());
                let mut u16_pos = 0u32;
                for (seg, is_val, is_dot) in parts {
                    full_stats.push_str(seg);
                    let len = encode_utf16(seg).len() as u32;
                    spans.push((u16_pos, len, is_val, is_dot));
                    u16_pos += len;
                }
                let stats_u16 = encode_utf16(&full_stats);
                let stats_layout = self.dwrite.CreateTextLayout(
                    &stats_u16,
                    &self.fmt_throughput_base,
                    rw,
                    14.0,
                )?;
                let dot_brush =
                    solid(&self.d2d_ctx, Rgba::hex(0xe7eff9, 0.42 * primary_reveal))?;
                for (start, len, is_val, is_dot) in spans {
                    let tr = DWRITE_TEXT_RANGE {
                        startPosition: start,
                        length: len,
                    };
                    if is_val {
                        stats_layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, tr)?;
                        stats_layout.SetDrawingEffect(&label, tr)?;
                    } else if is_dot {
                        stats_layout.SetDrawingEffect(&dot_brush, tr)?;
                    } else {
                        stats_layout.SetDrawingEffect(&muted, tr)?;
                    }
                }
                self.d2d_ctx.DrawTextLayout(
                    Vector2 {
                        X: rx,
                        Y: base_y + 82.0 + y_pri,
                    },
                    &stats_layout,
                    &muted,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );

                // Floating horizontal divider + Weekly Quotas (secondary reveal)
                if secondary_reveal > 0.01 {
                    let y_sec = 3.0 * (1.0 - secondary_reveal);
                    let hdiv = make_linear_grad(
                        &self.d2d_ctx,
                        Vector2 {
                            X: base_x + 154.0 + col_shift,
                            Y: base_y + 102.0,
                        },
                        Vector2 {
                            X: base_x + 336.0 + col_shift,
                            Y: base_y + 102.0,
                        },
                        &[
                            (0.0, Rgba::hex(0xffffff, 0.0)),
                            (0.20, Rgba::hex(0xffffff, 0.12 * secondary_reveal)),
                            (0.80, Rgba::hex(0xffffff, 0.12 * secondary_reveal)),
                            (1.0, Rgba::hex(0xffffff, 0.0)),
                        ],
                    )?;
                    self.d2d_ctx.DrawLine(
                        Vector2 {
                            X: base_x + 154.0 + col_shift,
                            Y: base_y + 102.0,
                        },
                        Vector2 {
                            X: base_x + 336.0 + col_shift,
                            Y: base_y + 102.0,
                        },
                        &hdiv,
                        1.0,
                        None,
                    );

                    let q_muted =
                        solid(&self.d2d_ctx, Rgba::hex(0xe7eff9, 0.83 * secondary_reveal))?;
                    let q_label =
                        solid(&self.d2d_ctx, Rgba::hex(0xe2e8f0, 0.86 * secondary_reveal))?;
                    let q_ink =
                        solid(&self.d2d_ctx, Rgba::hex(0xf8fafc, 0.96 * secondary_reveal))?;
                    let q_low_ink =
                        solid(&self.d2d_ctx, Rgba::hex(0xfda4af, secondary_reveal))?;

                    draw_text(
                        &self.d2d_ctx,
                        "周额度剩余",
                        &self.fmt_quota_name,
                        D2D_RECT_F {
                            left: rx,
                            top: base_y + 107.0 + y_sec,
                            right: rx + 80.0,
                            bottom: base_y + 120.5 + y_sec,
                        },
                        &q_muted,
                    );

                    let mut rows: Vec<(String, Option<u32>)> = Vec::with_capacity(4);
                    rows.push((
                        "Codex".into(),
                        snap.weekly.codex.as_ref().map(|q| q.remaining_pct_x10),
                    ));
                    if snap.weekly.antigravity_groups.is_empty() {
                        rows.push(("Antigravity".into(), None));
                    } else {
                        for (idx, g) in snap.weekly.antigravity_groups.iter().take(3).enumerate() {
                            let name = if idx == 0 {
                                if g.label == "账号" {
                                    "Antigravity".into()
                                } else {
                                    format!("Antigravity {}", g.label)
                                }
                            } else {
                                g.label.clone()
                            };
                            rows.push((name, Some(g.remaining_pct_x10)));
                        }
                    }

                    // Match CSS `grid-template-columns: max-content minmax(48px, 1fr) 32px; column-gap: 8px`
                    let mut max_name_w: f32 = 42.0;
                    for (name, _) in &rows {
                        let nu16 = encode_utf16(name);
                        let nl = self.dwrite.CreateTextLayout(
                            &nu16,
                            &self.fmt_quota_name,
                            110.0,
                            16.0,
                        )?;
                        let mut nm = DWRITE_TEXT_METRICS::default();
                        nl.GetMetrics(&mut nm)?;
                        if nm.width > max_name_w {
                            max_name_w = nm.width;
                        }
                    }
                    let val_col_w = 32.0;
                    let gap = 7.0;
                    let tx0 = (rx + max_name_w + gap).min(rx + rw - val_col_w - gap - 48.0);
                    let tx1 = rx + rw - val_col_w - gap;

                    for (i, (name, rem_x10)) in rows.iter().enumerate() {
                        let ry = base_y + 123.0 + (i as f32) * 18.0 + y_sec;
                        let is_low = is_low_weekly_quota(*rem_x10);
                        draw_text(
                            &self.d2d_ctx,
                            name,
                            &self.fmt_quota_name,
                            D2D_RECT_F {
                                left: rx,
                                top: ry,
                                right: tx0 - 4.0,
                                bottom: ry + 16.0,
                            },
                            &q_label,
                        );

                        // Track capsule (height 9.5, border 0.5px)
                        let track_rect = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: tx0,
                                top: ry + 3.25,
                                right: tx1,
                                bottom: ry + 12.75,
                            },
                            radiusX: 4.75,
                            radiusY: 4.75,
                        };
                        let tr_bg = if is_low {
                            solid(&self.d2d_ctx, Rgba::hex(0xf43f5e, 0.14 * secondary_reveal))?
                        } else {
                            solid(&self.d2d_ctx, Rgba::hex(0xffffff, 0.09 * secondary_reveal))?
                        };
                        let tr_bd = if is_low {
                            solid(&self.d2d_ctx, Rgba::hex(0xfb7185, 0.52 * secondary_reveal))?
                        } else {
                            solid(&self.d2d_ctx, Rgba::hex(0xffffff, 0.13 * secondary_reveal))?
                        };
                        self.d2d_ctx.FillRoundedRectangle(&track_rect, &tr_bg);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&track_rect, &tr_bd, 0.5, None);

                        if let Some(pct_x10) = *rem_x10 {
                            let frac = (pct_x10 as f32 / 1000.0).clamp(0.0, 1.0);
                            let inner_w = (tx1 - tx0 - 3.0) * frac;
                            if inner_w > 1.0 {
                                let fx0 = tx0 + 1.5;
                                let fx1 = fx0 + inner_w;
                                let fy0 = ry + 4.75;
                                let fy1 = ry + 11.25;
                                let fill_rect = D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: fx0,
                                        top: fy0,
                                        right: fx1,
                                        bottom: fy1,
                                    },
                                    radiusX: 3.25,
                                    radiusY: 3.25,
                                };
                                // Gradient spans the ACTUAL filled width [fx0..fx1] (1:1 CSS .track > i)
                                let fill_brush = if is_low {
                                    make_linear_grad(
                                        &self.d2d_ctx,
                                        Vector2 { X: fx0, Y: fy0 },
                                        Vector2 { X: fx1, Y: fy0 },
                                        &[
                                            (0.0, LOW_QUOTA_BAR[0].with_alpha(secondary_reveal)),
                                            (1.0, LOW_QUOTA_BAR[1].with_alpha(secondary_reveal)),
                                        ],
                                    )?
                                } else {
                                    make_linear_grad(
                                        &self.d2d_ctx,
                                        Vector2 { X: fx0, Y: fy0 },
                                        Vector2 { X: fx1, Y: fy0 },
                                        &[
                                            (0.0, pal.bar[0].with_alpha(secondary_reveal)),
                                            (0.52, pal.bar[1].with_alpha(secondary_reveal)),
                                            (1.0, pal.bar[2].with_alpha(secondary_reveal)),
                                        ],
                                    )?
                                };
                                self.d2d_ctx.FillRoundedRectangle(&fill_rect, &fill_brush);

                                // Crisp 0.5 DIP top inner white highlight (inset 0 .5px 0 rgba(255,255,255,.48))
                                if inner_w > 5.0 {
                                    let hi = solid(
                                        &self.d2d_ctx,
                                        Rgba::hex(0xffffff, 0.48 * secondary_reveal),
                                    )?;
                                    self.d2d_ctx.DrawLine(
                                        Vector2 {
                                            X: fx0 + 2.5,
                                            Y: fy0 + 0.5,
                                        },
                                        Vector2 {
                                            X: fx1 - 2.5,
                                            Y: fy0 + 0.5,
                                        },
                                        &hi,
                                        0.6,
                                        Some(&self.round_stroke),
                                    );
                                }
                            }
                        }

                        let val_str = match *rem_x10 {
                            Some(v) if v % 10 == 0 => format!("{}%", v / 10),
                            Some(v) => format!("{:.1}%", v as f64 / 10.0),
                            None => "—".into(),
                        };
                        draw_text_shadowed(
                            &self.d2d_ctx,
                            &val_str,
                            &self.fmt_quota_val,
                            D2D_RECT_F {
                                left: rx + rw - val_col_w - 2.0,
                                top: ry,
                                right: rx + rw,
                                bottom: ry + 16.0,
                            },
                            if is_low { &q_low_ink } else { &q_ink },
                            &shadow_brush,
                        );
                    }
                }
            }

            // 4. Exact G2 #rim-bevel (1.8 DIP + 0.9 DIP Gaussian blur @ 0.26) & #rim-specular (1.0 DIP @ 0.56)
            // Centered on clip_path and clipped to the interior half — exact 1:1 match to web/index.html:150-153 & styles.css:54-55!
            let p0 = Vector2 {
                X: clip_x as f32,
                Y: clip_y as f32,
            };
            let p1 = Vector2 {
                X: (clip_x + pose.width) as f32,
                Y: (clip_y + pose.height) as f32,
            };
            // Analytical 3-layer Gaussian decomposition of stroke-width=1.8 convolved with sigma=0.9 DIP:
            // At x=0 -> 0.68 (exact 0.683), x=0.9 -> 0.47 (exact 0.477), x=1.8 -> 0.15 (exact 0.157).
            for &(stroke_w, gauss_weight) in &[(5.4_f32, 0.15_f32), (3.6_f32, 0.32_f32), (1.8_f32, 0.21_f32)] {
                let k = 0.26 * gauss_weight;
                let rim_bevel = make_linear_grad(
                    &self.d2d_ctx,
                    p0,
                    p1,
                    &[
                        (0.0, Rgba::hex(0xffffff, 0.78 * k)),
                        (0.52, Rgba::hex(0xffffff, 0.12 * k)),
                        (1.0, pal.caustic[1].with_alpha(0.44 * k)),
                    ],
                )?;
                self.d2d_ctx
                    .DrawGeometry(&clip_path, &rim_bevel, stroke_w, None);
            }

            let rim_spec = make_linear_grad(
                &self.d2d_ctx,
                p0,
                p1,
                &[
                    (0.0, Rgba::hex(0xffffff, 0.90 * 0.56)),
                    (0.24, Rgba::hex(0xffffff, 0.48 * 0.56)),
                    (0.62, Rgba::hex(0xffffff, 0.14 * 0.56)),
                    (1.0, pal.caustic[1].with_alpha(0.52 * 0.56)),
                ],
            )?;
            // Exact SVG stroke-width="1.0" centered on clip_path (0.5 DIP = 1.0 physical px at 2x inside clip)
            self.d2d_ctx
                .DrawGeometry(&clip_path, &rim_spec, 1.0, None);

            self.d2d_ctx.PopLayer();
            let _ = self.d2d_ctx.EndDraw(None, None);
            self.d2d_ctx.SetTarget(&self.d2d_target);
        }
        Ok(())
    }
}

fn draw_glass_capsule(
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    alpha: f32,
) -> Result<()> {
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    let bg = solid(ctx, Rgba::hex(0xffffff, 0.08 * alpha))?;
    let bd = solid(ctx, Rgba::hex(0xffffff, 0.12 * alpha))?;
    let hi = solid(ctx, Rgba::hex(0xffffff, 0.20 * alpha))?;
    unsafe {
        ctx.FillRoundedRectangle(&rr, &bg);
        ctx.DrawRoundedRectangle(&rr, &bd, 0.5, None);
        if rect.right - rect.left > radius * 1.4 {
            ctx.DrawLine(
                Vector2 {
                    X: rect.left + radius * 0.7,
                    Y: rect.top + 0.55,
                },
                Vector2 {
                    X: rect.right - radius * 0.7,
                    Y: rect.top + 0.55,
                },
                &hi,
                0.5,
                None,
            );
        }
    }
    Ok(())
}

fn compile_hlsl(source: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    let mut blob = None;
    let mut err = None;
    unsafe {
        let res = D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut blob,
            Some(&mut err),
        );
        if let Err(e) = res {
            if let Some(eb) = err {
                let msg = std::slice::from_raw_parts(
                    eb.GetBufferPointer() as *const u8,
                    eb.GetBufferSize(),
                );
                eprintln!(
                    "HLSL compile error ({entry}): {}",
                    String::from_utf8_lossy(msg)
                );
            }
            return Err(e);
        }
        let b = blob.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

fn make_text_fmt(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    para: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
) -> Result<IDWriteTextFormat> {
    let font: Vec<u16> = "Segoe UI Variable Text\0".encode_utf16().collect();
    let locale: Vec<u16> = "zh-CN\0".encode_utf16().collect();
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            PCWSTR(font.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale.as_ptr()),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(para)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }
}

fn solid(ctx: &ID2D1DeviceContext, c: Rgba) -> Result<ID2D1SolidColorBrush> {
    unsafe {
        ctx.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: c.r,
                g: c.g,
                b: c.b,
                a: c.a,
            },
            None,
        )
    }
}

fn make_linear_grad(
    ctx: &ID2D1DeviceContext,
    start: Vector2,
    end: Vector2,
    stops: &[(f32, Rgba)],
) -> Result<ID2D1LinearGradientBrush> {
    let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(pos, c)| D2D1_GRADIENT_STOP {
            position: pos,
            color: D2D1_COLOR_F {
                r: c.r,
                g: c.g,
                b: c.b,
                a: c.a,
            },
        })
        .collect();
    unsafe {
        let coll = ID2D1RenderTarget::CreateGradientStopCollection(
            ctx,
            &d2d_stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        ctx.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: start,
                endPoint: end,
            },
            None,
            &coll,
        )
    }
}

fn encode_utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn draw_text(
    ctx: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let wide = encode_utf16(text);
    unsafe {
        ctx.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn draw_text_shadowed(
    ctx: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
    shadow: &ID2D1SolidColorBrush,
) {
    let sh_rect = D2D_RECT_F {
        left: rect.left,
        top: rect.top + 1.0,
        right: rect.right,
        bottom: rect.bottom + 1.0,
    };
    draw_text(ctx, text, fmt, sh_rect, shadow);
    draw_text(ctx, text, fmt, rect, brush);
}

fn rgba_arr(c: Rgba) -> [f32; 4] {
    [c.r, c.g, c.b, c.a]
}

fn smoothstep_f32(v: f32) -> f32 {
    let t = v.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn fmt_k(val: Option<u64>) -> String {
    let Some(v) = val else {
        return "—".into();
    };
    if v >= 1_000_000 {
        let s = format!("{:.2}", v as f64 / 1_000_000.0);
        format!("{}M", s.trim_end_matches('0').trim_end_matches('.'))
    } else if v >= 1_000 {
        let s = format!("{:.1}", v as f64 / 1_000.0);
        format!("{}k", s.trim_end_matches('0').trim_end_matches('.'))
    } else {
        v.to_string()
    }
}

fn fmt_rate_opt(val: Option<u64>) -> String {
    match val {
        Some(v) => format!("{:.1}", v as f64 / 10.0),
        None => "—".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hud_core::geometry::evaluate_morph;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };

    fn audit_backbuffer(r: &HudRenderer) -> (usize, usize, usize) {
        let back: ID3D11Texture2D = unsafe { r.swap_chain.GetBuffer(0).unwrap() };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { back.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging = None;
        unsafe { r.d3d_device.CreateTexture2D(&desc, None, Some(&mut staging)).unwrap() };
        let staging = staging.unwrap();
        unsafe { r.d3d_ctx.CopyResource(&staging, &back) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { r.d3d_ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap() };
        let stride = mapped.RowPitch as usize;
        let pixels = unsafe {
            std::slice::from_raw_parts(mapped.pData as *const u8, stride * desc.Height as usize)
                .to_vec()
        };
        unsafe { r.d3d_ctx.Unmap(&staging, 0) };

        let mut premul_violations = 0usize;
        for y in 0..desc.Height as usize {
            let row = &pixels[y * stride..y * stride + (desc.Width as usize) * 4];
            for x in 0..desc.Width as usize {
                let b = row[x * 4];
                let g = row[x * 4 + 1];
                let rr = row[x * 4 + 2];
                let a = row[x * 4 + 3];
                if b > a || g > a || rr > a {
                    premul_violations += 1;
                }
            }
        }
        // Check 451px horizontal slice across the lower dark belly (y=310, x=40..491 at 2x DPI)
        let slice_y = 310usize.min(desc.Height as usize - 1);
        let row = &pixels[slice_y * stride..slice_y * stride + (desc.Width as usize) * 4];
        let x0 = 40usize;
        let x1 = (x0 + 451).min(desc.Width as usize);
        let mut max_run = 1usize;
        let mut cur_run = 1usize;
        let mut prev = (row[x0 * 4], row[x0 * 4 + 1], row[x0 * 4 + 2]);
        let mut uniq = std::collections::HashSet::new();
        uniq.insert(prev);
        for x in (x0 + 1)..x1 {
            let cur = (row[x * 4], row[x * 4 + 1], row[x * 4 + 2]);
            uniq.insert(cur);
            if cur == prev {
                cur_run += 1;
                if cur_run > max_run {
                    max_run = cur_run;
                }
            } else {
                cur_run = 1;
                prev = cur;
            }
        }
        (premul_violations, max_run, uniq.len())
    }

    #[test]
    fn shader_banding_and_premul_regression() {
        let mut r = HudRenderer::new(2.0).expect("HudRenderer::new(2.0)");
        let pose = evaluate_morph(0.0, 0.0, true, 330.0);

        // 1. Standby (dark glass belly without edge wave)
        let standby = HudSnapshot::default();
        r.render_frame(&standby, pose, true, 0.14, 0.25, false)
            .expect("render standby");
        let (v0, run0, uniq0) = audit_backbuffer(&r);
        assert_eq!(v0, 0, "standby premultiplied alpha violation");
        assert!(
            run0 <= 6,
            "standby 451px belly max_flat_run={run0}px exceeded smooth limit (unique={uniq0})"
        );

        // 2. Active edge wave (Streaming)
        let mut streaming = HudSnapshot::default();
        streaming.seq = 2;
        streaming.atmosphere = AtmosphereState::Streaming;
        streaming.used_pct_x10 = Some(620);
        r.render_frame(&streaming, pose, true, 0.14, 0.25, false)
            .expect("render streaming");
        let (v1, run1, uniq1) = audit_backbuffer(&r);
        assert_eq!(v1, 0, "streaming premultiplied alpha violation");
        assert!(
            run1 <= 6,
            "streaming 451px belly max_flat_run={run1}px exceeded smooth limit (unique={uniq1})"
        );
    }
}
