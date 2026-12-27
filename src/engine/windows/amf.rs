//! Encodage par la puce vidéo AMD, en appelant directement AMF (fourni avec le pilote).

use super::amf_sys::*;
use crate::bits::{headers_from_extradata, Codec};
use crate::engine::video::{EncoderSpec, Rate};
use crate::log;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

pub type Res<T> = Result<T, String>;

/// Appel d'une méthode d'interface AMF : call!(objet, Methode, arguments...)
macro_rules! call {
    ($o:expr, $m:ident $(, $a:expr)*) => {
        ((*(*$o).pVtbl).$m.expect(stringify!($m)))($o $(, $a)*)
    };
}

const IID_BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b7248, data2: 0xb6f0, data3: 0x4321,
    data41: 0xb6, data42: 0x91, data43: 0xba, data44: 0xa4, data45: 0x74, data46: 0x0f, data47: 0x9f, data48: 0xcb,
};

const IID_SURFACE: AMFGuid = AMFGuid {
    data1: 0x3075dbe3, data2: 0x8718, data3: 0x4cfa,
    data41: 0x86, data42: 0xfb, data43: 0x21, data44: 0x14, data45: 0xc0, data46: 0xa5, data47: 0xa4, data48: 0x51,
};

const HEADER_VERSION: u64 = (1 << 48) | (5 << 32) | (3 << 16);

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn check(what: &str, r: AMF_RESULT::Type) -> Res<()> {
    if r == AMF_RESULT::AMF_OK {
        return Ok(());
    }
    let hint = match r {
        AMF_RESULT::AMF_NOT_SUPPORTED => " (non pris en charge par la carte)",
        AMF_RESULT::AMF_NO_DEVICE => " (pas de carte AMD compatible)",
        _ => "",
    };
    Err(format!("{what} : erreur AMF {r}{hint}"))
}

pub struct Encoder {
    ctx: *mut AMFContext,
    comp: *mut AMFComponent,
    codec: Codec,
    pub headers: Vec<Vec<u8>>,
}

// AMF protège ses objets par des verrous internes : l'envoi et la lecture se font sur deux fils.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            if !self.comp.is_null() {
                call!(self.comp, Terminate);
                call!(self.comp, Release);
            }
            call!(self.ctx, Terminate);
            call!(self.ctx, Release);
        }
    }
}

unsafe fn factory() -> Res<*mut AMFFactory> {
    type Init = unsafe extern "C" fn(u64, *mut *mut AMFFactory) -> AMF_RESULT::Type;
    type Version = unsafe extern "C" fn(*mut u64) -> AMF_RESULT::Type;
    let flags = if cfg!(test) { Default::default() } else { LOAD_LIBRARY_SEARCH_SYSTEM32 };
    let dll = LoadLibraryExW(w!("amfrt64.dll"), None, flags)
        .map_err(|_| "amfrt64.dll introuvable : Sillage a besoin d'une carte AMD et de son pilote".to_string())?;
    let init = GetProcAddress(dll, s!("AMFInit")).ok_or("AMFInit absent du pilote")?;
    let version = GetProcAddress(dll, s!("AMFQueryVersion")).ok_or("AMFQueryVersion absent du pilote")?;
    let init: Init = std::mem::transmute(init);
    let version: Version = std::mem::transmute(version);
    let mut v = 0;
    check("AMFQueryVersion", version(&mut v))?;
    log!("AMF {}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff);
    let mut f = null_mut();
    check("AMFInit", init(v.min(HEADER_VERSION), &mut f))?;
    Ok(f)
}

impl Encoder {
    /// `device` : pointeur ID3D11Device de la carte qui affiche le jeu.
    pub unsafe fn new(device: *mut c_void, s: &EncoderSpec, width: u32, height: u32) -> Res<Encoder> {
        let f = factory()?;
        let mut ctx = null_mut();
        check("CreateContext", call!(f, CreateContext, &mut ctx))?;
        let mut enc = Encoder { ctx, comp: null_mut(), codec: s.codec, headers: vec![] };
        check("InitDX11", call!(ctx, InitDX11, device, AMF_DX_VERSION::AMF_DX11_1))?;
        let id = wide(match s.codec {
            Codec::H264 => "AMFVideoEncoderVCE_AVC",
            Codec::Hevc => "AMFVideoEncoderHW_HEVC",
            Codec::Av1 => "AMFVideoEncoderHW_AV1",
        });
        check("Création de l'encodeur", call!(f, CreateComponent, ctx, id.as_ptr(), &mut enc.comp))?;
        enc.configure(s, width, height)?;
        check(
            "Démarrage de l'encodeur",
            call!(enc.comp, Init, AMF_SURFACE_FORMAT::AMF_SURFACE_NV12, width as i32, height as i32),
        )?;
        enc.headers = enc.extradata(s.codec);
        Ok(enc)
    }

    unsafe fn set(&self, name: &str, v: AMFVariantStruct) -> Res<()> {
        let n = wide(name);
        check(&format!("Réglage {name}"), call!(self.comp, SetProperty, n.as_ptr(), v))
    }

    /// Réglage de confort : un pilote ancien peut l'ignorer sans que ce soit grave.
    unsafe fn try_int(&self, name: &str, v: i64) {
        if let Err(e) = self.set(name, int(v)) {
            log!("  ignoré : {e}");
        }
    }

    unsafe fn configure(&self, s: &EncoderSpec, width: u32, height: u32) -> Res<()> {
        let gop = s.fps as i64 * s.key_seconds as i64;
        let (qp, bits) = match s.rate {
            Rate::Quality(q) => (q as i64, None),
            Rate::Constant(k) => (0, Some(k as i64 * 1000)),
        };
        let quality_first = bits.is_some() || qp < 30;
        let size = AMFVariantStruct {
            type_: AMF_VARIANT_TYPE::AMF_VARIANT_SIZE,
            __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 {
                sizeValue: AMFSize { width: width as i32, height: height as i32 },
            },
        };
        let rate = AMFVariantStruct {
            type_: AMF_VARIANT_TYPE::AMF_VARIANT_RATE,
            __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 { rateValue: AMFRate { num: s.fps, den: 1 } },
        };
        // L'usage remet les autres réglages à zéro : il passe toujours en premier.
        // La pré-analyse reste coupée : elle tourne sur les unités de calcul dont le jeu a besoin.
        match s.codec {
            Codec::H264 => {
                self.set("Usage", int(0))?;
                self.set("FrameSize", size)?;
                self.set("FrameRate", rate)?;
                self.set("Profile", int(100))?;
                self.set("QualityPreset", int(if quality_first { 2 } else { 1 }))?;
                match bits {
                    None => {
                        self.set("RateControlMethod", int(0))?;
                        self.set("QPI", int(qp))?;
                        self.set("QPP", int(qp))?;
                    }
                    Some(b) => self.constant("", 1, b)?,
                }
                self.set("IDRPeriod", int(gop))?;
                self.try_int("BPicturesPattern", 0);
                self.try_bool("EnablePreAnalysis", false);
                self.color("InColor", "OutColor");
                self.try_int("QueryTimeout", 50);
            }
            Codec::Hevc => {
                self.set("HevcUsage", int(0))?;
                self.set("HevcFrameSize", size)?;
                self.set("HevcFrameRate", rate)?;
                self.set("HevcQualityPreset", int(if quality_first { 0 } else { 10 }))?;
                match bits {
                    None => {
                        self.set("HevcRateControlMethod", int(0))?;
                        self.set("HevcQP_I", int(qp))?;
                        self.set("HevcQP_P", int(qp))?;
                    }
                    Some(b) => self.constant("Hevc", 3, b)?,
                }
                self.set("HevcGOPSize", int(gop))?;
                self.try_int("HevcGOPSPerIDR", 1);
                self.try_bool("HevcEnablePreAnalysis", false);
                self.color("HevcInColor", "HevcOutColor");
                self.try_int("HevcQueryTimeout", 50);
            }
            Codec::Av1 => {
                self.set("Av1Usage", int(0))?;
                let align = match (width, height) {
                    (w, h) if w % 64 == 0 && h % 16 == 0 => 1,
                    (1920, 1080) => 2, // codé en 1082 lignes, voir mp4.rs
                    _ => 3,
                };
                self.set("Av1AlignmentMode", int(align))?;
                self.set("Av1FrameSize", size)?;
                self.set("Av1FrameRate", rate)?;
                self.set("Av1QualityPreset", int(if quality_first { 30 } else { 100 }))?;
                match bits {
                    None => {
                        self.set("Av1RateControlMethod", int(0))?;
                        // L'échelle AV1 va jusqu'à 255 au lieu de 51.
                        self.set("Av1QIndex_Intra", int(qp * 4))?;
                        self.set("Av1QIndex_Inter", int(qp * 4))?;
                    }
                    Some(b) => self.constant("Av1", 3, b)?,
                }
                self.set("Av1GOPSize", int(gop))?;
                self.try_bool("Av1EnablePreAnalysis", false);
                self.color("Av1InputColor", "Av1OutputColor");
                self.try_int("Av1QueryTimeout", 50);
            }
        }
        Ok(())
    }

    /// Débit constant pour le stream, avec une seconde de réserve : les serveurs n'aiment pas les pics.
    unsafe fn constant(&self, prefix: &str, method: i64, bits: i64) -> Res<()> {
        self.set(&format!("{prefix}RateControlMethod"), int(method))?;
        self.set(&format!("{prefix}TargetBitrate"), int(bits))?;
        self.try_int(&format!("{prefix}PeakBitrate"), bits);
        self.try_int(&format!("{prefix}VBVBufferSize"), bits);
        Ok(())
    }

    unsafe fn try_bool(&self, name: &str, v: bool) {
        let v = AMFVariantStruct {
            type_: AMF_VARIANT_TYPE::AMF_VARIANT_BOOL,
            __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 { boolValue: v as u8 },
        };
        if let Err(e) = self.set(name, v) {
            log!("  ignoré : {e}");
        }
    }

    /// Couleurs BT.709 en entrée comme en sortie.
    unsafe fn color(&self, input: &str, output: &str) {
        for p in [input, output] {
            for (suffix, v) in [("Profile", 1), ("TransferChar", 1), ("Primaries", 1)] {
                self.try_int(&format!("{p}{suffix}"), v);
            }
        }
    }

    unsafe fn extradata(&self, codec: Codec) -> Vec<Vec<u8>> {
        let name = wide(match codec {
            Codec::H264 => "ExtraData",
            Codec::Hevc => "HevcExtraData",
            Codec::Av1 => "Av1ExtraData",
        });
        let mut v: AMFVariantStruct = std::mem::zeroed();
        let r = call!(self.comp, GetProperty, name.as_ptr(), &mut v);
        if r != AMF_RESULT::AMF_OK || v.type_ != AMF_VARIANT_TYPE::AMF_VARIANT_INTERFACE {
            return vec![];
        }
        let i = v.__bindgen_anon_1.pInterface;
        if i.is_null() {
            return vec![];
        }
        let mut buf: *mut AMFBuffer = null_mut();
        call!(i, QueryInterface, &IID_BUFFER, &mut buf as *mut _ as *mut *mut c_void);
        call!(i, Release);
        headers_from_extradata(codec, &take(buf))
    }

    /// Envoie une image NV12, à encoder seule si `key`. `false` : l'encodeur est plein, réessayer plus tard.
    pub unsafe fn submit(&self, texture: *mut c_void, pts: i64, key: bool) -> Res<bool> {
        let mut surf = null_mut();
        check(
            "CreateSurfaceFromDX11Native",
            call!(self.ctx, CreateSurfaceFromDX11Native, texture, &mut surf, null_mut()),
        )?;
        call!(surf, SetPts, pts);
        if key {
            let (name, v) = match self.codec {
                Codec::H264 => ("ForcePictureType", 2),
                Codec::Hevc => ("HevcForcePictureType", 2),
                Codec::Av1 => ("Av1ForceFrameType", 1),
            };
            // Sans ce réglage, l'image clé suivante arrive au plus tard deux secondes après.
            call!(surf, SetProperty, wide(name).as_ptr(), int(v));
        }
        let r = call!(self.comp, SubmitInput, surf as *mut AMFData);
        call!(surf, Release);
        match r {
            AMF_RESULT::AMF_INPUT_FULL => Ok(false),
            AMF_RESULT::AMF_NEED_MORE_INPUT => Ok(true),
            r => check("SubmitInput", r).map(|_| true),
        }
    }

    pub fn drain(&self) {
        unsafe { call!(self.comp, Drain) };
    }

    /// Attend une image encodée. `None` : flux terminé. Vide : rien pour l'instant.
    pub fn output(&self) -> Res<Option<Vec<u8>>> {
        unsafe {
            let mut data: *mut AMFData = null_mut();
            let r = call!(self.comp, QueryOutput, &mut data);
            if !data.is_null() {
                let mut buf: *mut AMFBuffer = null_mut();
                call!(data, QueryInterface, &IID_BUFFER, &mut buf as *mut _ as *mut *mut c_void);
                call!(data, Release);
                return Ok(Some(take(buf)));
            }
            match r {
                AMF_RESULT::AMF_EOF => Ok(None),
                AMF_RESULT::AMF_OK | AMF_RESULT::AMF_REPEAT | AMF_RESULT::AMF_NEED_MORE_INPUT => {
                    std::thread::sleep(Duration::from_millis(1));
                    Ok(Some(vec![]))
                }
                r => check("QueryOutput", r).map(|_| None),
            }
        }
    }
}

/// Décodeur vidéo de la carte. Contrairement à celui de Windows, il lit le HEVC et l'AV1 sans rien installer.
pub struct Decoder {
    ctx: *mut AMFContext,
    comp: *mut AMFComponent,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            if !self.comp.is_null() {
                call!(self.comp, Terminate);
                call!(self.comp, Release);
            }
            call!(self.ctx, Terminate);
            call!(self.ctx, Release);
        }
    }
}

pub enum Decoded {
    Image(Surface),
    /// Rien pour l'instant.
    Nothing,
    End,
}

/// Image décodée. Le décodeur ne la réutilise pas tant qu'elle existe.
pub struct Surface(*mut AMFSurface);

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { call!(self.0, Release) };
    }
}

impl Surface {
    /// Pointeur ID3D11Texture2D, valable tant que cette image existe.
    pub fn texture(&self) -> *mut c_void {
        unsafe {
            let plane = call!(self.0, GetPlaneAt, 0);
            if plane.is_null() { null_mut() } else { call!(plane, GetNative) }
        }
    }

    pub fn pts(&self) -> i64 {
        unsafe { call!(self.0, GetPts) }
    }
}

impl Decoder {
    /// `device` : pointeur ID3D11Device.
    pub unsafe fn new(device: *mut c_void, codec: Codec, width: u32, height: u32) -> Res<Decoder> {
        let f = factory()?;
        let mut ctx = null_mut();
        check("CreateContext", call!(f, CreateContext, &mut ctx))?;
        let mut d = Decoder { ctx, comp: null_mut() };
        check("InitDX11", call!(ctx, InitDX11, device, AMF_DX_VERSION::AMF_DX11_1))?;
        let id = wide(match codec {
            Codec::H264 => "AMFVideoDecoderUVD_H264_AVC",
            Codec::Hevc => "AMFVideoDecoderHW_H265_HEVC",
            Codec::Av1 => "AMFVideoDecoderHW_AV1",
        });
        check("Création du décodeur", call!(f, CreateComponent, ctx, id.as_ptr(), &mut d.comp))?;
        check(
            "Démarrage du décodeur",
            call!(d.comp, Init, AMF_SURFACE_FORMAT::AMF_SURFACE_NV12, width as i32, height as i32),
        )?;
        Ok(d)
    }

    /// Envoie une image encodée. `false` : le décodeur est plein, réessayer après avoir lu ses images.
    pub fn submit(&self, data: &[u8], pts: i64) -> Res<bool> {
        unsafe {
            let mut b: *mut AMFBuffer = null_mut();
            check("AllocBuffer", call!(self.ctx, AllocBuffer, AMF_MEMORY_TYPE::AMF_MEMORY_HOST, data.len() as _, &mut b))?;
            let p = call!(b, GetNative) as *mut u8;
            if p.is_null() {
                call!(b, Release);
                return Err("AllocBuffer : tampon vide".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            call!(b, SetPts, pts);
            let r = call!(self.comp, SubmitInput, b as *mut AMFData);
            call!(b, Release);
            match r {
                AMF_RESULT::AMF_INPUT_FULL | AMF_RESULT::AMF_DECODER_NO_FREE_SURFACES => Ok(false),
                AMF_RESULT::AMF_NEED_MORE_INPUT | AMF_RESULT::AMF_REPEAT => Ok(true),
                r => check("SubmitInput", r).map(|_| true),
            }
        }
    }

    /// `false` : le décodeur est plein, réessayer.
    pub fn drain(&self) -> bool {
        unsafe { call!(self.comp, Drain) == AMF_RESULT::AMF_OK }
    }

    pub fn output(&self) -> Res<Decoded> {
        unsafe {
            let mut data: *mut AMFData = null_mut();
            let r = call!(self.comp, QueryOutput, &mut data);
            if !data.is_null() {
                let mut s: *mut AMFSurface = null_mut();
                call!(data, QueryInterface, &IID_SURFACE, &mut s as *mut _ as *mut *mut c_void);
                call!(data, Release);
                return if s.is_null() { Err("image décodée illisible".into()) } else { Ok(Decoded::Image(Surface(s))) };
            }
            match r {
                AMF_RESULT::AMF_EOF => Ok(Decoded::End),
                AMF_RESULT::AMF_OK | AMF_RESULT::AMF_REPEAT | AMF_RESULT::AMF_NEED_MORE_INPUT => Ok(Decoded::Nothing),
                r => check("QueryOutput", r).map(|_| Decoded::Nothing),
            }
        }
    }
}

fn int(v: i64) -> AMFVariantStruct {
    AMFVariantStruct {
        type_: AMF_VARIANT_TYPE::AMF_VARIANT_INT64,
        __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 { int64Value: v },
    }
}

/// Copie le contenu d'un tampon AMF puis le libère.
unsafe fn take(buf: *mut AMFBuffer) -> Vec<u8> {
    if buf.is_null() {
        return vec![];
    }
    let p = call!(buf, GetNative) as *const u8;
    let n = call!(buf, GetSize) as usize;
    let v = if p == null() { vec![] } else { std::slice::from_raw_parts(p, n).to_vec() };
    call!(buf, Release);
    v
}
