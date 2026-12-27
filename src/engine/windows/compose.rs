//! Assemble les calques d'une scène sur la carte, avec Direct2D, avant la conversion pour l'encodeur.

use super::{Ctx, Res};
use crate::engine::api::Thumbnail;
use crate::engine::scene::{Content, Placed};
use std::sync::Arc;
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

pub struct Canvas {
    ctx: ID2D1DeviceContext,
    pub texture: ID3D11Texture2D,
    size: (u32, u32),
    /// Images déjà envoyées à la carte.
    sent: Vec<(Arc<Thumbnail>, ID2D1Bitmap1)>,
}

fn format(kind: DXGI_FORMAT, alpha: D2D1_ALPHA_MODE, options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    let pixel = D2D1_PIXEL_FORMAT { format: kind, alphaMode: alpha };
    D2D1_BITMAP_PROPERTIES1 { pixelFormat: pixel, dpiX: 96.0, dpiY: 96.0, bitmapOptions: options, ..Default::default() }
}

impl Canvas {
    pub unsafe fn new(d3d: &ID3D11Device, size: (u32, u32)) -> Res<Canvas> {
        let what = "Direct2D";
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).ctx(what)?;
        let device = factory.CreateDevice(&d3d.cast::<IDXGIDevice>().ctx(what)?).ctx(what)?;
        let ctx = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).ctx(what)?;
        let d = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let mut texture = None;
        d3d.CreateTexture2D(&d, None, Some(&mut texture)).ctx(what)?;
        let texture = texture.ok_or(what)?;
        let p = format(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_IGNORE, D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
        let target = ctx.CreateBitmapFromDxgiSurface(&texture.cast::<IDXGISurface>().ctx(what)?, Some(&p)).ctx(what)?;
        ctx.SetTarget(&target);
        Ok(Canvas { ctx, texture, size, sent: vec![] })
    }

    unsafe fn upload(&mut self, t: &Arc<Thumbnail>) -> Res<ID2D1Bitmap1> {
        if let Some((_, b)) = self.sent.iter().find(|s| Arc::ptr_eq(&s.0, t)) {
            return Ok(b.clone());
        }
        // Direct2D attend des couleurs déjà multipliées par l'opacité.
        let mut px = t.rgba.clone();
        for p in px.as_chunks_mut::<4>().0.iter_mut().filter(|p| p[3] < 255) {
            (0..3).for_each(|i| p[i] = (p[i] as u32 * p[3] as u32 / 255) as u8);
        }
        let p = format(DXGI_FORMAT_R8G8B8A8_UNORM, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE);
        let size = D2D_SIZE_U { width: t.width, height: t.height };
        let b = self.ctx.CreateBitmap(size, Some(px.as_ptr() as _), t.width * 4, &p).ctx("calque")?;
        self.sent.push((t.clone(), b.clone()));
        Ok(b)
    }

    /// Dessine la scène dans `texture`. `capture` : l'image du jeu et ses dimensions utiles.
    pub unsafe fn draw(&mut self, capture: &ID3D11Texture2D, used: (u32, u32), layers: &[Placed]) -> Res<()> {
        let pictures: Vec<Option<Arc<Thumbnail>>> = layers.iter().map(Placed::picture).collect();
        self.sent.retain(|s| pictures.iter().flatten().any(|p| Arc::ptr_eq(p, &s.0)));
        let mut items = vec![];
        for (l, t) in layers.iter().zip(&pictures) {
            let (bitmap, size) = match (&l.content, t) {
                (Content::Capture, _) => {
                    let p = format(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_IGNORE, D2D1_BITMAP_OPTIONS_NONE);
                    let surface: IDXGISurface = capture.cast().ctx("capture")?;
                    (self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&p)).ctx("capture")?, used)
                }
                (_, Some(t)) => (self.upload(t)?, (t.width, t.height)),
                (_, None) => continue,
            };
            items.push((bitmap, size, l.fit(size, self.size)));
        }
        self.ctx.BeginDraw();
        self.ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
        for (bitmap, size, (x, y, w, h)) in &items {
            let to = D2D_RECT_F { left: *x as f32, top: *y as f32, right: (x + w) as f32, bottom: (y + h) as f32 };
            let from = D2D_RECT_F { left: 0.0, top: 0.0, right: size.0 as f32, bottom: size.1 as f32 };
            self.ctx.DrawBitmap(bitmap, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&from), None);
        }
        self.ctx.EndDraw(None, None).ctx("assemblage des calques")
    }
}
