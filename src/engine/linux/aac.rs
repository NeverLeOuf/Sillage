//! Son AAC par la bibliothèque de Fraunhofer.

use crate::engine::audio::RATE;

/// Encodeur AAC-LC stéréo.
pub struct Aac {
    enc: fdk_aac::enc::Encoder,
    /// AudioSpecificConfig, à mettre dans le MP4 et le flux RTMP.
    pub config: Vec<u8>,
    /// Retard propre à l'encodeur, en échantillons.
    pub delay: i64,
}

impl Aac {
    pub fn new(bits_per_second: u32) -> Result<Aac, String> {
        use fdk_aac::enc::*;
        let enc = Encoder::new(EncoderParams {
            bit_rate: BitRate::Cbr(bits_per_second),
            sample_rate: RATE as u32,
            transport: Transport::Raw,
            channels: ChannelMode::Stereo,
            audio_object_type: AudioObjectType::Mpeg4LowComplexity,
        })
        .map_err(|e| format!("encodeur son : {e}"))?;
        let i = enc.info().map_err(|e| format!("encodeur son : {e}"))?;
        Ok(Aac { config: i.confBuf[..i.confSize as usize].to_vec(), delay: i.nDelay as i64, enc })
    }

    pub fn encode(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        let mut out = vec![0; 2048];
        let n = self.enc.encode(pcm, &mut out).ok()?.output_size;
        out.truncate(n);
        (n > 0).then_some(out)
    }
}
