//! Russian GigaAM v3 E2E-CTC. Read one weight at a time so the 272 MB
//! file and the full expanded network never have to reside in RAM.
use candle_core::{quantized::gguf_file::Content, Device, Result, Tensor};
use candle_nn::ops;
use std::fs::File;

const CPU: &Device = &Device::Cpu;
const WIDTH: usize = 768;
const HEADS: usize = 16;
const DIM: usize = WIDTH / HEADS;

struct Net {
    file: File,
    data: Content,
}
impl Net {
    fn get(&mut self, name: &str) -> Result<Tensor> {
        self.data.tensor(&mut self.file, name, CPU)?.dequantize(CPU)
    }
    fn linear(&mut self, x: &Tensor, name: &str) -> Result<Tensor> {
        let w = self.get(&format!("{name}.weight"))?.flatten_from(1)?;
        x.matmul(&w.t()?)?
            .broadcast_add(&self.get(&format!("{name}.bias"))?)
    }
    fn norm(&mut self, x: &Tensor, name: &str) -> Result<Tensor> {
        ops::layer_norm(
            x,
            &self.get(&format!("{name}.weight"))?,
            &self.get(&format!("{name}.bias"))?,
            1e-5,
        )
    }
    fn features(&mut self, pcm: &[i16]) -> Result<Tensor> {
        // Only the nonnegative half of a 320-point real DFT is needed.
        let win = self.get("frontend.window")?.to_vec1::<f32>()?;
        let frames: Vec<f32> = pcm
            .windows(320)
            .step_by(160)
            .flat_map(|frame| frame.iter().zip(&win).map(|(&x, w)| x as f32 * w / 32768.))
            .collect();
        let len = frames.len() / 320;
        let x = Tensor::from_vec(frames, (len, 320), CPU)?;
        let basis: Vec<_> = (0..320)
            .flat_map(|i| {
                (0..161).flat_map(move |j| {
                    let angle = std::f64::consts::TAU * (i * j) as f64 / 320.;
                    [angle.cos() as f32, angle.sin() as f32]
                })
            })
            .collect();
        let power = x
            .matmul(&Tensor::from_vec(basis, (320, 322), CPU)?)?
            .sqr()?
            .reshape(((), 161, 2))?
            .sum(2)?;
        power
            .matmul(&self.get("frontend.mel_filterbank")?.t()?)?
            .clamp(1e-9f32, 1e9f32)?
            .log()
    }
    fn downsample(&mut self, x: &Tensor, idx: usize) -> Result<Tensor> {
        let y = x.t()?.contiguous()?.unsqueeze(0)?.conv1d(
            &self.get(&format!("enc.pre_encode.conv.{idx}.weight"))?,
            2,
            2,
            1,
            1,
        )?;
        y.squeeze(0)?
            .t()?
            .broadcast_add(&self.get(&format!("enc.pre_encode.conv.{idx}.bias"))?)?
            .relu()?
            .contiguous()
    }
    fn ff(&mut self, x: &Tensor, block: &str, name: &str) -> Result<Tensor> {
        let h = self.norm(x, &format!("{block}.norm_{name}"))?;
        let h = self
            .linear(&h, &format!("{block}.{name}.linear1"))?
            .silu()?;
        x + self
            .linear(&h, &format!("{block}.{name}.linear2"))?
            .affine(0.5, 0.)?
    }
    fn attention(&mut self, x: &Tensor, b: &str, cos: &Tensor, sin: &Tensor) -> Result<Tensor> {
        let h = self.norm(x, &format!("{b}.norm_attn"))?;
        // In GigaAM the rotary embedding precedes the Q/K projections.
        let n = h.dim(0)?;
        let pairs = h.reshape((n, HEADS, DIM))?;
        let halves = pairs.chunk(2, 2)?;
        let rotated = Tensor::cat(&[&halves[1].neg()?, &halves[0]], 2)?;
        let input =
            (pairs.broadcast_mul(cos)? + rotated.broadcast_mul(sin)?)?.reshape((n, WIDTH))?;
        let mut project = |input: &Tensor, suffix: &str| {
            self.linear(input, &format!("{b}.attn.linear_{suffix}"))?
                .reshape((n, HEADS, DIM))?
                .transpose(0, 1)?
                .contiguous()
        };
        let q = project(&input, "q")?;
        let k = project(&input, "k")?;
        let v = project(&h, "v")?;
        let scores = q.matmul(&k.t()?)?.affine(1. / (DIM as f64).sqrt(), 0.)?;
        let attn = ops::softmax_last_dim(&scores)?
            .matmul(&v)?
            .transpose(0, 1)?
            .contiguous()?
            .reshape((n, WIDTH))?;
        x + self.linear(&attn, &format!("{b}.attn.linear_out"))?
    }
    fn convolution(&mut self, x: &Tensor, b: &str) -> Result<Tensor> {
        let h = self.norm(x, &format!("{b}.norm_conv"))?;
        let parts = self
            .linear(&h, &format!("{b}.conv.pointwise1"))?
            .chunk(2, 1)?;
        let h = (&parts[0] * ops::sigmoid(&parts[1])?)?;
        // Five-tap channelwise convolution without 768 individual matmuls.
        let n = h.dim(0)?;
        let padded = h.pad_with_zeros(0, 2, 2)?;
        let kernel = self
            .get(&format!("{b}.conv.depthwise.weight"))?
            .reshape((WIDTH, 5))?
            .t()?
            .contiguous()?;
        let mut y = self
            .get(&format!("{b}.conv.depthwise.bias"))?
            .broadcast_as((n, WIDTH))?;
        for i in 0..5 {
            y = (y + padded.narrow(0, i, n)?.broadcast_mul(&kernel.get(i)?)?)?;
        }
        let y = self.norm(&y, &format!("{b}.conv.ln"))?.silu()?;
        x + self.linear(&y, &format!("{b}.conv.pointwise2"))?
    }
}

fn collapse(ids: &[u32], tokens: &[String]) -> String {
    let mut s = String::new();
    let mut previous = 256;
    for &i in ids {
        if i != previous && i != 0 && i < 256 {
            if let Some(piece) = tokens.get(i as usize) {
                s.push_str(piece)
            }
        }
        previous = i;
    }
    s.replace('▁', " ").trim().to_owned()
}

pub fn infer(mut file: File, pcm: &[i16], cancel: impl Fn() -> bool) -> Result<String> {
    let data = Content::read(&mut file)?;
    let vocab = data.metadata["tokenizer.ggml.tokens"]
        .to_vec()?
        .iter()
        .map(|t| t.to_string().cloned())
        .collect::<Result<Vec<_>>>()?;
    let mut net = Net { file, data };
    let mel = net.features(pcm)?;
    let x = net.downsample(&mel, 0)?;
    let mut x = net.downsample(&x, 2)?;
    let n = x.dim(0)?;
    let theta: Vec<_> = (0..n)
        .flat_map(|t| {
            (0..DIM).map(move |i| t as f32 / 5000f32.powf((i % (DIM / 2)) as f32 * 2. / DIM as f32))
        })
        .collect();
    let theta = Tensor::from_vec(theta, (n, 1, DIM), CPU)?;
    let (cos, sin) = (theta.cos()?, theta.sin()?);
    for idx in 0..16 {
        if cancel() {
            candle_core::bail!("cancelled")
        }
        let b = format!("enc.blocks.{idx}");
        x = net.ff(&x, &b, "ff1")?;
        x = net.attention(&x, &b, &cos, &sin)?;
        x = net.convolution(&x, &b)?;
        x = net.ff(&x, &b, "ff2")?;
        x = net.norm(&x, &format!("{b}.norm_out"))?;
    }
    let ids = net.linear(&x, "head.ctc")?.argmax(1)?.to_vec1::<u32>()?;
    Ok(collapse(&ids, &vocab))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ctc_keeps_letters_separated_by_blank() {
        assert_eq!(
            collapse(
                &[0, 1, 1, 2, 2, 256, 2, 3, 256],
                &["".into(), "▁да".into(), "н".into(), "ые".into()]
            ),
            "данные"
        );
    }
    #[test]
    #[ignore = "Pinned GGUF and Russian synthetic test recordings"]
    fn fixture() {
        let path = std::env::var("DV_GIGA").unwrap();
        for file in std::env::var("DV_PCM").unwrap().split(':') {
            let bytes = std::fs::read(file).unwrap();
            let pcm: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(i16::from_le_bytes)
                .collect();
            let start = std::time::Instant::now();
            let text = infer(File::open(&path).unwrap(), &pcm, || false).unwrap();
            println!("{file} {:?} {text}", start.elapsed());
            assert!(!text.is_empty());
            // Optional UTF-8 sidecar with one expected fragment per line.
            if let Ok(expected) = std::fs::read_to_string(format!("{file}.expected")) {
                for phrase in expected.lines() {
                    assert!(text.contains(phrase), "Missing {phrase}");
                }
            }
        }
    }
}
