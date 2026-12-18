//! Inference for the pinned Whisper Tiny GGUF. Keep the full acoustic
//! context, but only expand the current encoder layer. Decode one new token
//! per step and reuse previous keys and values.
use candle_core::{quantized::gguf_file::Content, Device, Result, Tensor};
use candle_nn::ops;
use std::io::Cursor;
const CPU: &Device = &Device::Cpu;
const WIDTH: usize = 384;
const HEADS: usize = 6;
const DIM: usize = WIDTH / HEADS;

pub(super) struct Weights {
    data: Cursor<Vec<u8>>,
    meta: Content,
}
impl Weights {
    pub(super) fn new(bytes: Vec<u8>) -> Result<Self> {
        let mut data = Cursor::new(bytes);
        let meta = Content::read(&mut data)?;
        Ok(Self { data, meta })
    }
    fn get(&mut self, name: &str) -> Result<Tensor> {
        self.meta.tensor(&mut self.data, name, CPU)?.dequantize(CPU)
    }
    fn affine(&mut self, name: &str) -> Result<Affine> {
        Ok(Affine(
            self.get(&format!("{name}.weight"))?,
            self.get(&format!("{name}.bias"))?,
        ))
    }
    fn attention(&mut self, path: &str) -> Result<Attention> {
        Ok(Attention {
            norm: self.affine(&format!("{path}_layer_norm"))?,
            query: self.affine(&format!("{path}.q_proj"))?,
            key: self.get(&format!("{path}.k_proj.weight"))?,
            value: self.affine(&format!("{path}.v_proj"))?,
            out: self.affine(&format!("{path}.out_proj"))?,
        })
    }
    fn block(&mut self, path: &str) -> Result<Block> {
        Ok(Block {
            attn: self.attention(&format!("{path}.self_attn"))?,
            norm: self.affine(&format!("{path}.final_layer_norm"))?,
            expand: self.affine(&format!("{path}.fc1"))?,
            project: self.affine(&format!("{path}.fc2"))?,
        })
    }
    pub(super) fn encode(&mut self, mel: Tensor, cancel: &impl Fn() -> bool) -> Result<Tensor> {
        let mut x = mel;
        for stride in 1..=2 {
            let Affine(kernel, bias) = self.affine(&format!("model.encoder.conv{stride}"))?;
            x = x
                .conv1d(&kernel, 1, stride, 1, 1)?
                .broadcast_add(&bias.reshape((1, WIDTH, 1))?)?
                .gelu()?;
        }
        let x = x.squeeze(0)?.t()?.contiguous()?;
        let half = WIDTH / 2;
        let step = 10000f32.ln() / (half - 1) as f32;
        let angles: Vec<f32> = (0..x.dim(0)?)
            .flat_map(|t| (0..half).map(move |i| t as f32 * (-(i as f32) * step).exp()))
            .collect();
        let angles = Tensor::from_vec(angles, (x.dim(0)?, half), CPU)?;
        let mut x = (x + Tensor::cat(&[angles.sin()?, angles.cos()?], 1)?)?;
        for i in 0..4 {
            if cancel() {
                candle_core::bail!("cancelled")
            }
            let block = self.block(&format!("model.encoder.layers.{i}"))?;
            let h = block.attn.norm.norm(&x)?;
            let kv = block.attn.kv(&h)?;
            let x1 = (&x + block.attn.apply(&h, &kv)?)?;
            x = block.ff(x1)?;
        }
        self.affine("model.encoder.layer_norm")?.norm(&x)
    }
    pub(super) fn decoder(
        mut self,
        features: Tensor,
        cancel: &impl Fn() -> bool,
    ) -> Result<Decoder> {
        let mut layers = Vec::new();
        for i in 0..4 {
            if cancel() {
                candle_core::bail!("cancelled")
            }
            let path = format!("model.decoder.layers.{i}");
            let cross = self.attention(&format!("{path}.encoder_attn"))?;
            let audio = cross.kv(&features)?;
            layers.push(Layer {
                block: self.block(&path)?,
                audio,
                cross,
                history: None,
            });
        }
        Ok(Decoder {
            layers,
            norm: self.affine("model.decoder.layer_norm")?,
            position: self.get("model.decoder.embed_positions.weight")?,
            vocab: self.get("model.decoder.embed_tokens.weight")?,
            used: 0,
        })
    }
}

struct Affine(Tensor, Tensor);
impl Affine {
    fn linear(&self, x: &Tensor) -> Result<Tensor> {
        x.matmul(&self.0.t()?)?.broadcast_add(&self.1)
    }
    fn norm(&self, x: &Tensor) -> Result<Tensor> {
        ops::layer_norm(x, &self.0, &self.1, 1e-5)
    }
}

struct Attention {
    norm: Affine,
    query: Affine,
    key: Tensor,
    value: Affine,
    out: Affine,
}
struct Pair {
    k: Tensor,
    v: Tensor,
}
fn heads(x: Tensor) -> Result<Tensor> {
    x.reshape(((), HEADS, DIM))?.transpose(0, 1)?.contiguous()
}
impl Attention {
    fn kv(&self, h: &Tensor) -> Result<Pair> {
        Ok(Pair {
            k: heads(h.matmul(&self.key.t()?)?)?,
            v: heads(self.value.linear(h)?)?,
        })
    }
    fn apply(&self, h: &Tensor, kv: &Pair) -> Result<Tensor> {
        let q = heads(self.query.linear(h)?)?;
        let n = h.dim(0)?;
        // One head at a time bounds the two 1500x1500 temporary matrices.
        let mut pieces = Vec::with_capacity(HEADS);
        for i in 0..HEADS {
            let scores = q
                .get(i)?
                .matmul(&kv.k.get(i)?.t()?)?
                .affine(1. / (DIM as f64).sqrt(), 0.)?;
            pieces.push(ops::softmax_last_dim(&scores)?.matmul(&kv.v.get(i)?)?);
        }
        self.out
            .linear(&Tensor::cat(&pieces, 1)?.reshape((n, WIDTH))?)
    }
}
struct Block {
    attn: Attention,
    norm: Affine,
    expand: Affine,
    project: Affine,
}
impl Block {
    fn ff(&self, x: Tensor) -> Result<Tensor> {
        let hidden = self.expand.linear(&self.norm.norm(&x)?)?.gelu()?;
        x + self.project.linear(&hidden)?
    }
}
struct Layer {
    block: Block,
    cross: Attention,
    audio: Pair,
    history: Option<Pair>,
}
impl Layer {
    fn token(&mut self, x: Tensor) -> Result<Tensor> {
        let attn = &self.block.attn;
        let h = attn.norm.norm(&x)?;
        let mut kv = attn.kv(&h)?;
        if let Some(old) = self.history.take() {
            kv = Pair {
                k: Tensor::cat(&[old.k, kv.k], 1)?,
                v: Tensor::cat(&[old.v, kv.v], 1)?,
            };
        }
        // No causal mask is needed: the history ends at the current token.
        let x = (x + attn.apply(&h, &kv)?)?;
        self.history = Some(kv);
        let h = self.cross.norm.norm(&x)?;
        self.block.ff((x + self.cross.apply(&h, &self.audio)?)?)
    }
}
pub(super) struct Decoder {
    layers: Vec<Layer>,
    norm: Affine,
    position: Tensor,
    vocab: Tensor,
    used: usize,
}
impl Decoder {
    pub(super) fn scores(&mut self, ids: &[u32]) -> Result<Vec<f32>> {
        let mut x = None;
        for &id in &ids[self.used..] {
            let mut h =
                (self.vocab.narrow(0, id as usize, 1)? + self.position.narrow(0, self.used, 1)?)?;
            for layer in &mut self.layers {
                h = layer.token(h)?;
            }
            self.used += 1;
            x = Some(h);
        }
        let Some(last) = x else {
            candle_core::bail!("missing token")
        };
        self.norm
            .norm(&last)?
            .matmul(&self.vocab.t()?)?
            .flatten_all()?
            .to_vec1()
    }
}
