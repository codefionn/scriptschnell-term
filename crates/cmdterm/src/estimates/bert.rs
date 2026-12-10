//! all-MiniLM-L6-v2, a six-layer BERT encoder whose mean-pooled output is
//! a sentence embedding: the weights from its `model.safetensors`, and the
//! forward pass on the CPU. `gpu.rs` runs the same pass with compute
//! shaders.

use std::path::Path;

pub const HIDDEN: usize = 384;
pub const HEADS: usize = 12;
pub const HEAD: usize = HIDDEN / HEADS;
pub const FFN: usize = 1536;
pub const LAYERS: usize = 6;
/// Tokens per command, `[CLS]` and `[SEP]` included. Longer ones are cut.
pub const MAX_TOKENS: usize = 128;
const EPS: f32 = 1e-12;

/// One encoder layer. Linear weights are `[out][in]`, as PyTorch keeps
/// them; query, key and value sit in one matrix of `3 * HIDDEN` rows.
pub struct Layer {
    pub qkv_w: Vec<f32>,
    pub qkv_b: Vec<f32>,
    pub out_w: Vec<f32>,
    pub out_b: Vec<f32>,
    pub ln1_g: Vec<f32>,
    pub ln1_b: Vec<f32>,
    pub ffn1_w: Vec<f32>,
    pub ffn1_b: Vec<f32>,
    pub ffn2_w: Vec<f32>,
    pub ffn2_b: Vec<f32>,
    pub ln2_g: Vec<f32>,
    pub ln2_b: Vec<f32>,
}

pub struct Weights {
    word: Vec<f32>,
    position: Vec<f32>,
    /// The first token type's row: a command is one segment.
    token_type: Vec<f32>,
    emb_ln_g: Vec<f32>,
    emb_ln_b: Vec<f32>,
    pub layers: Vec<Layer>,
}

impl Weights {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file = Safetensors::parse(&bytes)?;
        let get = |name: &str, len: usize| file.tensor(name, len);
        let mut layers = Vec::with_capacity(LAYERS);
        for i in 0..LAYERS {
            let p = format!("encoder.layer.{i}.");
            let t = |rest: &str, len: usize| get(&format!("{p}{rest}"), len);
            let mut qkv_w = t("attention.self.query.weight", HIDDEN * HIDDEN)?;
            qkv_w.extend(t("attention.self.key.weight", HIDDEN * HIDDEN)?);
            qkv_w.extend(t("attention.self.value.weight", HIDDEN * HIDDEN)?);
            let mut qkv_b = t("attention.self.query.bias", HIDDEN)?;
            qkv_b.extend(t("attention.self.key.bias", HIDDEN)?);
            qkv_b.extend(t("attention.self.value.bias", HIDDEN)?);
            layers.push(Layer {
                qkv_w,
                qkv_b,
                out_w: t("attention.output.dense.weight", HIDDEN * HIDDEN)?,
                out_b: t("attention.output.dense.bias", HIDDEN)?,
                ln1_g: t("attention.output.LayerNorm.weight", HIDDEN)?,
                ln1_b: t("attention.output.LayerNorm.bias", HIDDEN)?,
                ffn1_w: t("intermediate.dense.weight", FFN * HIDDEN)?,
                ffn1_b: t("intermediate.dense.bias", FFN)?,
                ffn2_w: t("output.dense.weight", HIDDEN * FFN)?,
                ffn2_b: t("output.dense.bias", HIDDEN)?,
                ln2_g: t("output.LayerNorm.weight", HIDDEN)?,
                ln2_b: t("output.LayerNorm.bias", HIDDEN)?,
            });
        }
        let word = file.tensor_any("embeddings.word_embeddings.weight")?;
        if word.is_empty() || word.len() % HIDDEN != 0 {
            return Err("embeddings.word_embeddings.weight has the wrong shape".into());
        }
        let mut token_type = file.tensor_any("embeddings.token_type_embeddings.weight")?;
        token_type.truncate(HIDDEN);
        Ok(Self {
            word,
            position: get("embeddings.position_embeddings.weight", 512 * HIDDEN)?,
            token_type,
            emb_ln_g: get("embeddings.LayerNorm.weight", HIDDEN)?,
            emb_ln_b: get("embeddings.LayerNorm.bias", HIDDEN)?,
            layers,
        })
    }

    /// The input of the first layer: word, position and token type
    /// embeddings summed and normalized, `ids.len()` rows of [`HIDDEN`].
    pub fn embed(&self, ids: &[u32]) -> Vec<f32> {
        let vocab = self.word.len() / HIDDEN;
        let mut out = vec![0.0; ids.len() * HIDDEN];
        for (i, &id) in ids.iter().enumerate().take(MAX_TOKENS) {
            let id = (id as usize).min(vocab - 1);
            let row = &mut out[i * HIDDEN..(i + 1) * HIDDEN];
            let word = &self.word[id * HIDDEN..(id + 1) * HIDDEN];
            let position = &self.position[i * HIDDEN..(i + 1) * HIDDEN];
            for d in 0..HIDDEN {
                row[d] = word[d] + position[d] + self.token_type[d];
            }
            layer_norm(row, &self.emb_ln_g, &self.emb_ln_b);
        }
        out
    }

    /// The sentence embedding of `ids`, on the CPU.
    pub fn forward(&self, ids: &[u32]) -> Vec<f32> {
        let rows = ids.len().min(MAX_TOKENS);
        let mut h = self.embed(&ids[..rows]);
        let mut qkv = vec![0.0; rows * 3 * HIDDEN];
        let mut ctx = vec![0.0; rows * HIDDEN];
        let mut tmp = vec![0.0; rows * HIDDEN];
        let mut ffn = vec![0.0; rows * FFN];
        for layer in &self.layers {
            matmul(
                &h,
                &layer.qkv_w,
                &layer.qkv_b,
                &mut qkv,
                rows,
                3 * HIDDEN,
                HIDDEN,
            );
            attention(&qkv, &mut ctx, rows);
            matmul(
                &ctx,
                &layer.out_w,
                &layer.out_b,
                &mut tmp,
                rows,
                HIDDEN,
                HIDDEN,
            );
            for (t, x) in tmp.iter_mut().zip(&h) {
                *t += x;
            }
            for row in tmp.chunks_exact_mut(HIDDEN) {
                layer_norm(row, &layer.ln1_g, &layer.ln1_b);
            }
            matmul(
                &tmp,
                &layer.ffn1_w,
                &layer.ffn1_b,
                &mut ffn,
                rows,
                FFN,
                HIDDEN,
            );
            for v in &mut ffn {
                *v = gelu(*v);
            }
            matmul(
                &ffn,
                &layer.ffn2_w,
                &layer.ffn2_b,
                &mut h,
                rows,
                HIDDEN,
                FFN,
            );
            for (x, t) in h.iter_mut().zip(&tmp) {
                *x += t;
            }
            for row in h.chunks_exact_mut(HIDDEN) {
                layer_norm(row, &layer.ln2_g, &layer.ln2_b);
            }
        }
        pool(&h, rows)
    }
}

/// The mean of `rows` rows of [`HIDDEN`], scaled to length 1.
pub fn pool(hidden: &[f32], rows: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; HIDDEN];
    for row in hidden.chunks_exact(HIDDEN).take(rows) {
        for (o, v) in out.iter_mut().zip(row) {
            *o += v;
        }
    }
    normalize(&mut out);
    out
}

pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v {
            *x /= norm;
        }
    }
}

/// `y[r][c] = b[c] + x[r] . w[c]`, with `x` `rows * k` and `w` `n * k`.
fn matmul(x: &[f32], w: &[f32], b: &[f32], y: &mut [f32], rows: usize, n: usize, k: usize) {
    for r in 0..rows {
        let xr = &x[r * k..(r + 1) * k];
        for c in 0..n {
            y[r * n + c] = b[c] + dot(xr, &w[c * k..(c + 1) * k]);
        }
    }
}

/// Eight running sums, so the compiler can use vector registers.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (ac, bc) = (a.chunks_exact(8), b.chunks_exact(8));
    let tail: f32 = (ac.remainder().iter().zip(bc.remainder()))
        .map(|(x, y)| x * y)
        .sum();
    for (x, y) in ac.zip(bc) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    acc.iter().sum::<f32>() + tail
}

/// Self-attention of every head over all `rows` tokens, from the query,
/// key and value rows in `qkv`.
fn attention(qkv: &[f32], ctx: &mut [f32], rows: usize) {
    let scale = 1.0 / (HEAD as f32).sqrt();
    let mut scores = vec![0.0f32; rows];
    for h in 0..HEADS {
        for i in 0..rows {
            let q = &qkv[i * 3 * HIDDEN + h * HEAD..][..HEAD];
            let mut max = f32::NEG_INFINITY;
            for (j, s) in scores.iter_mut().enumerate() {
                let k = &qkv[j * 3 * HIDDEN + HIDDEN + h * HEAD..][..HEAD];
                *s = dot(q, k) * scale;
                max = max.max(*s);
            }
            let mut sum = 0.0;
            for s in &mut scores {
                *s = (*s - max).exp();
                sum += *s;
            }
            let out = &mut ctx[i * HIDDEN + h * HEAD..][..HEAD];
            out.fill(0.0);
            for (j, s) in scores.iter().enumerate() {
                let v = &qkv[j * 3 * HIDDEN + 2 * HIDDEN + h * HEAD..][..HEAD];
                for d in 0..HEAD {
                    out[d] += s * v[d];
                }
            }
            for o in out {
                *o /= sum;
            }
        }
    }
}

fn layer_norm(row: &mut [f32], g: &[f32], b: &[f32]) {
    let n = row.len() as f32;
    let mean = row.iter().sum::<f32>() / n;
    let var = row.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / n;
    let inv = 1.0 / (var + EPS).sqrt();
    for ((x, g), b) in row.iter_mut().zip(g).zip(b) {
        *x = (*x - mean) * inv * g + b;
    }
}

/// BERT's GELU, with the error function.
fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf(x * std::f32::consts::FRAC_1_SQRT_2))
}

/// Abramowitz and Stegun 7.1.26, within 1.5e-7; the shader uses the same.
fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = ((((1.061_405_4 * t - 1.453_152) * t + 1.421_413_8) * t - 0.284_496_74) * t
        + 0.254_829_6)
        * t;
    let y = 1.0 - poly * (-x * x).exp();
    if x < 0.0 { -y } else { y }
}

/// The tensors of a `.safetensors` file: a little-endian length, a JSON
/// header naming each tensor's type, shape and byte range, then the data.
struct Safetensors<'a> {
    header: serde_json::Map<String, serde_json::Value>,
    data: &'a [u8],
}

impl<'a> Safetensors<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, String> {
        let len = bytes
            .get(..8)
            .map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")) as usize)
            .ok_or("not a safetensors file")?;
        let header = bytes.get(8..8 + len).ok_or("cut safetensors header")?;
        let header: serde_json::Value =
            serde_json::from_slice(header).map_err(|e| format!("safetensors header: {e}"))?;
        let serde_json::Value::Object(header) = header else {
            return Err("safetensors header is not an object".into());
        };
        Ok(Self {
            header,
            data: &bytes[8 + len..],
        })
    }

    /// Tensor `name` as f32, which must have `len` values.
    fn tensor(&self, name: &str, len: usize) -> Result<Vec<f32>, String> {
        let values = self.tensor_any(name)?;
        if values.len() != len {
            return Err(format!("{name} has {} values, not {len}", values.len()));
        }
        Ok(values)
    }

    fn tensor_any(&self, name: &str) -> Result<Vec<f32>, String> {
        let info = (self.header.get(name))
            .or_else(|| self.header.get(&format!("bert.{name}")))
            .ok_or_else(|| format!("the model has no {name}"))?;
        let offsets = info["data_offsets"]
            .as_array()
            .and_then(|o| Some((o.first()?.as_u64()? as usize, o.get(1)?.as_u64()? as usize)))
            .ok_or_else(|| format!("{name} has no data offsets"))?;
        let bytes =
            (self.data.get(offsets.0..offsets.1)).ok_or_else(|| format!("{name} is cut"))?;
        match info["dtype"].as_str() {
            Some("F32") => Ok(bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()),
            Some("F16") => Ok(bytes
                .chunks_exact(2)
                .map(|b| f16_to_f32(u16::from_le_bytes([b[0], b[1]])))
                .collect()),
            Some("BF16") => Ok(bytes
                .chunks_exact(2)
                .map(|b| f32::from_bits(u32::from(u16::from_le_bytes([b[0], b[1]])) << 16))
                .collect()),
            other => Err(format!("{name} has type {other:?}, not F32, F16 or BF16")),
        }
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let frac = u32::from(h & 0x3ff);
    let bits = match (exp, frac) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: shift until the leading bit is the implicit one.
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((f & 0x3ff) << 13)
        }
        (0x1f, _) => sign | 0x7f80_0000 | (frac << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_match_their_definitions() {
        for x in [-3.0f32, -1.0, -0.2, 0.0, 0.5, 2.0] {
            let erf_ref = libm_erf(f64::from(x));
            assert!((f64::from(erf(x)) - erf_ref).abs() < 1e-6, "erf({x})");
        }
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
        let a: Vec<f32> = (0..19).map(|i| i as f32).collect();
        assert_eq!(dot(&a, &a), a.iter().map(|x| x * x).sum::<f32>());
    }

    /// erf by its series, which converges for the values above.
    fn libm_erf(x: f64) -> f64 {
        let mut sum = 0.0;
        let mut term = x;
        for n in 0..60 {
            sum += term / f64::from(2 * n + 1);
            term *= -x * x / f64::from(n + 1);
        }
        sum * 2.0 / std::f64::consts::PI.sqrt()
    }
}
