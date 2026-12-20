//! CPU-only model package. Only the explicit Fetch command can access the
//! network. No title or calendar identifier is present in that operation.
use super::*;
use calendar_sync_core::{
    Category,
    model::{
        self,
        language::{BUNDLED, WEIGHTS},
    },
};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::llama::{Cache, Config, Llama};
use fs2::FileExt;
use reqwest::{blocking::Client, header, redirect};
use ring::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{BufRead, Read, Write},
    time::Duration,
};
use tokenizers::Tokenizer;

const MANIFEST: &[u8] = include_bytes!("calendar-model.txt");
const KEY: [u8; 32] = [
    112, 142, 30, 13, 33, 80, 0, 143, 204, 85, 219, 221, 53, 112, 125, 121, 110, 29, 193, 65, 87,
    151, 164, 107, 185, 154, 236, 74, 89, 51, 231, 216,
];
const SIGNATURE: [u8; 64] = [
    155, 102, 236, 224, 175, 106, 11, 185, 28, 203, 226, 130, 161, 33, 74, 132, 124, 141, 13, 22,
    158, 65, 241, 248, 168, 190, 212, 91, 181, 41, 35, 11, 51, 21, 182, 190, 141, 158, 47, 164, 5,
    144, 179, 39, 32, 145, 124, 24, 136, 131, 68, 200, 50, 68, 89, 114, 87, 147, 155, 152, 44, 45,
    165, 10,
];
const REVISION: &str = "12fd25f77366fa6b3b4b768ec3050bf629380bac";
const SIZE: u64 = 271165108;
const FOLDER: &str = "smollm2-135m-12fd25f7";
const FILES: [(&str, u64, &str); 2] = [
    (
        "tokenizer.json",
        2104556,
        "9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c",
    ),
    ("model.safetensors", 269060552, WEIGHTS),
];

fn verify_manifest(bytes: &[u8]) -> Result<()> {
    UnparsedPublicKey::new(&ED25519, KEY)
        .verify(bytes, &SIGNATURE)
        .map_err(|_| anyhow::anyhow!("Invalid offline model signature"))?;
    let mut s = format!("SmolLM2-135M-Instruct\nApache-2.0\n{REVISION}\n");
    for (f, size, hash) in FILES {
        s.push_str(&format!("{size} {hash} {f}\n"));
    }
    ensure!(s.as_bytes() == bytes, "Unverified model release");
    Ok(())
}

fn length(p: &Path) -> Result<u64> {
    match p.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file(), "Unexpected file in model storage");
            Ok(m.len())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}
fn checked(p: &Path, n: u64, digest: &str) -> Result<Vec<u8>> {
    ensure!(length(p)? == n, "The offline model is incomplete");
    let mut b = Vec::with_capacity(n as usize);
    fs::File::open(p)?.take(n + 1).read_to_end(&mut b)?;
    ensure!(
        b.len() as u64 == n && format!("{:x}", Sha256::digest(&b)) == digest,
        "Model verification failed. Download again or use the included classifier."
    );
    Ok(b)
}
fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}
fn complete(path: &Path) -> bool {
    directory(path)
        && FILES
            .iter()
            .all(|(f, n, _)| length(&path.join(f)).ok() == Some(*n))
}

fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bin = exe.parent()?;
    #[cfg(target_os = "macos")]
    let base = bin.parent()?.join("Resources");
    #[cfg(not(target_os = "macos"))]
    let base = bin.to_path_buf();
    #[cfg(target_os = "linux")]
    let base = if bin == Path::new("/usr/bin") {
        Path::new("/usr/share/synthesis-calendar-sync").to_path_buf()
    } else {
        base
    };
    let pack = base.join(FOLDER);
    complete(&pack).then_some(pack)
}
fn selected(dir: &Path) -> Result<PathBuf> {
    let p = dir.join(FOLDER);
    if complete(&p) {
        Ok(p)
    } else {
        bundled().context("Install the offline model from Manage first")
    }
}
fn received(root: &Path) -> Result<u64> {
    if !directory(root) {
        return Ok(0);
    }
    let mut total = 0;
    for (f, n, _) in FILES {
        let done = length(&root.join(f))?;
        if done == n {
            total += n;
        } else {
            total += length(&root.join(format!("{f}.part")))?.min(n);
        }
    }
    Ok(total)
}
#[cfg(target_os = "macos")]
fn ram() -> Option<u64> {
    let reply = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    if !reply.status.success() {
        return None;
    }
    std::str::from_utf8(&reply.stdout).ok()?.trim().parse().ok()
}
#[cfg(target_os = "linux")]
fn ram() -> Option<u64> {
    let host = fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)?;
    Some(
        fs::read_to_string("/sys/fs/cgroup/memory.max")
            .ok()
            .and_then(|n| n.trim().parse().ok())
            .map_or(host, |limit| host.min(limit)),
    )
}
#[cfg(windows)]
fn ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: m is initialized, writable and correctly sized for this synchronous call.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn ram() -> Option<u64> {
    None
}

fn recommend(memory: Option<u64>, cores: usize, room: bool) -> bool {
    memory.is_some_and(|bytes| bytes >= 4 * 1024 * 1024 * 1024) && cores >= 2 && room
}

pub(super) fn status(dir: &Path) -> Value {
    let root = dir.join(FOLDER);
    let packaged = bundled().is_some();
    let bytes = received(&root).ok();
    let free = dir.ancestors().find_map(|p| fs2::available_space(p).ok());
    let enough = packaged
        || free
            .is_some_and(|size| size >= SIZE.saturating_sub(bytes.unwrap_or_default()) + 1_048_576);
    let suitable = recommend(
        ram(),
        std::thread::available_parallelism().map_or(1, usize::from),
        enough,
    );
    json!({"model":BUNDLED,"license":"Apache-2.0","bytes":SIZE,"received":bytes,"recommended":suitable,
        "packaged":packaged,"installed":complete(&root),"free":free,"revision":REVISION,
        "manifest":verify_manifest(MANIFEST).is_ok()})
}

pub(super) fn lock(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let path = dir.join("model-install.lock");
    length(&path)?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    FileExt::try_lock_exclusive(&f).context("Another model download is running")?;
    Ok(f)
}
pub(super) fn clear(dir: &Path) -> Result<()> {
    let _guard = lock(dir)?;
    ensure!(
        !model::language::Selection::saved(dir).is_some_and(|s| s.name == BUNDLED),
        "Choose Calendar Lite before removing this model"
    );
    let root = dir.join(FOLDER);
    if !root.try_exists()? {
        return Ok(());
    }
    ensure!(directory(&root), "Unexpected model directory");
    for (f, _, _) in FILES {
        for file in [root.join(f), root.join(format!("{f}.part"))] {
            if file.try_exists()? {
                length(&file)?;
                fs::remove_file(file)?
            }
        }
    }
    fs::remove_dir(root)?;
    Ok(())
}

fn trusted(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.host_str().is_some_and(|h| {
            h == "huggingface.co" || h.ends_with(".huggingface.co") || h.ends_with(".hf.co")
        })
}
fn range_ok(header: &str, start: u64, end: u64, n: u64) -> bool {
    start <= end && end < n && header == format!("bytes {start}-{end}/{n}")
}
// A bounded step makes Pause and app termination deterministic. The previous
// selection stays active until all bytes pass the signature and example gates.
pub(super) fn fetch(dir: &Path) -> Result<Value> {
    verify_manifest(MANIFEST)?;
    let _guard = lock(dir)?;
    let root = dir.join(FOLDER);
    if !root.try_exists()? {
        fs::create_dir(&root)?;
    }
    ensure!(directory(&root), "Unexpected model directory");
    ensure!(
        fs2::available_space(&root)? >= SIZE.saturating_sub(received(&root)?) + 1024 * 1024,
        "Free at least 272 MB for the model"
    );
    for (name, n, hash) in FILES {
        let path = root.join(name);
        if length(&path)? == n && checked(&path, n, hash).is_ok() {
            continue;
        }
        let part = root.join(format!("{name}.part"));
        let start = length(&part)?;
        ensure!(start <= n, "Clear the damaged download before restarting");
        if start < n {
            let end = (start + 8 * 1024 * 1024 - 1).min(n - 1);
            let client = Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(45))
                .redirect(redirect::Policy::custom(|p| {
                    if p.previous().len() < 6 && trusted(p.url()) {
                        p.follow()
                    } else {
                        p.stop()
                    }
                }))
                .build()?;
            let response=client.get(format!("https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/resolve/{REVISION}/{name}"))
              .header(header::RANGE,format!("bytes={start}-{end}")).header(header::ACCEPT_ENCODING,"identity")
              .send().map_err(|_|anyhow::anyhow!("Download interrupted. Resume when online."))?;
            let exact = response.status() == reqwest::StatusCode::PARTIAL_CONTENT
                && response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|s| range_ok(s, start, end, n));
            let full = response.status() == reqwest::StatusCode::OK
                && response.content_length() == Some(n);
            ensure!(
                trusted(response.url()) && (exact || full),
                "Unverified download response. Resume or use the offline package."
            );
            let mut stream = response.take(n + 1);
            if full && start > 0 {
                ensure!(
                    std::io::copy(&mut stream.by_ref().take(start), &mut std::io::sink())? == start,
                    "Download interrupted"
                );
            }
            let mut chunk = Vec::new();
            stream.take(end - start + 1).read_to_end(&mut chunk)?;
            ensure!(
                chunk.len() as u64 == end - start + 1 && length(&part)? == start,
                "Download interrupted or replaced"
            );
            let mut out = OpenOptions::new().create(true).append(true).open(&part)?;
            out.write_all(&chunk)?;
            out.sync_all()?;
        }
        if length(&part)? == n {
            if let Err(e) = checked(&part, n, hash) {
                fs::remove_file(&part)?;
                return Err(e);
            }
            fs::rename(&part, &path)?;
        }
        break;
    }
    Ok(status(dir))
}

// A single constrained next-token decision. No free-form model output,
// command interpretation, network client, tools or account store in this path.
struct Local {
    network: Llama,
    tokens: Tokenizer,
    cache: Cache,
    references: Vec<(Category, Vec<f32>)>,
}
impl Local {
    fn load(dir: &Path) -> Result<Self> {
        verify_manifest(MANIFEST)?;
        let root = selected(dir)?;
        let bytes = |i: usize| {
            let (f, n, hash) = FILES[i];
            checked(&root.join(f), n, hash)
        };
        let tokens = Tokenizer::from_bytes(bytes(0)?)
            .map_err(|_| anyhow::anyhow!("Invalid model vocabulary"))?;
        let cfg = Config {
            hidden_size: 576,
            intermediate_size: 1536,
            vocab_size: 49152,
            num_hidden_layers: 30,
            num_attention_heads: 9,
            num_key_value_heads: 3,
            use_flash_attn: false,
            rms_norm_eps: 1e-5,
            rope_theta: 100000.,
            bos_token_id: Some(1),
            eos_token_id: None,
            rope_scaling: None,
            max_position_embeddings: 256,
            tie_word_embeddings: true,
        };
        let vb = VarBuilder::from_buffered_safetensors(bytes(1)?, DType::F32, &Device::Cpu)?;
        let network = Llama::load(vb, &cfg)?;
        let cache = Cache::new(false, DType::F32, &cfg, &Device::Cpu)?;
        Ok(Self {
            network,
            tokens,
            cache,
            references: Vec::new(),
        })
    }
    // Pool the model's input embeddings alongside the contextual logits.
    // The old last-token comparison mostly matched whatever name or place
    // came last. Neither the padding nor a category prompt enters the pool.
    fn features(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let seqs = texts
            .iter()
            .map(|s| {
                let ids = self
                    .tokens
                    .encode(s.to_lowercase(), false)
                    .map_err(|_| anyhow::anyhow!("Cannot encode title"))?;
                ensure!(!ids.is_empty() && ids.len() <= 90, "Unsupported title");
                Ok(ids.get_ids().to_vec())
            })
            .collect::<Result<Vec<_>>>()?;
        let width = seqs
            .iter()
            .map(Vec::len)
            .max()
            .context("Empty model input")?
            .max(8)
            .next_power_of_two();
        let mut ids = Vec::new();
        for entry in &seqs {
            ids.extend(std::iter::repeat_n(1u32, width - entry.len() + 1));
            ids.extend(entry);
        }
        let x = Tensor::from_slice(&ids, (texts.len(), width + 1), &Device::Cpu)?;
        let embeddings = self.network.embed(&x)?.to_vec3::<f32>()?;
        let out = self
            .network
            .forward(&x, 0, &mut self.cache)?
            .to_vec2::<f32>()?;
        Ok(out
            .into_iter()
            .zip(embeddings)
            .zip(seqs)
            .map(|((row, vectors), seq)| {
                let mut pooled = vec![0.; vectors[0].len()];
                for v in vectors.iter().rev().take(seq.len()) {
                    for (sum, x) in pooled.iter_mut().zip(v) {
                        *sum += *x;
                    }
                }
                let mut sample: Vec<f32> = row.into_iter().step_by(16).collect();
                let mean = sample.iter().sum::<f32>() / sample.len() as f32;
                for v in &mut sample {
                    *v -= mean;
                }
                let norm = sample
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
                    .sqrt()
                    .max(f32::EPSILON);
                for v in &mut sample {
                    *v /= norm;
                }
                let length = pooled
                    .iter()
                    .map(|v| v * v)
                    .sum::<f32>()
                    .sqrt()
                    .max(f32::EPSILON);
                sample.extend(pooled.into_iter().map(|v| v / length));
                sample
            })
            .collect())
    }
    fn classify(&mut self, title: &str) -> Result<Category> {
        let Some(evidence) = model::activity::evidence(title)? else {
            return Ok(Category::Unknown);
        };
        // Overlong encodings are unsupported input, not a failed worker.
        if self
            .tokens
            .encode(title.to_lowercase(), false)
            .map_or(true, |t| t.is_empty() || t.len() > 90)
        {
            return Ok(Category::Unknown);
        }
        let examples = std::str::from_utf8(model::EXAMPLES)?
            .lines()
            .filter_map(|row| row.split_once('\t'))
            .collect::<Vec<_>>();
        if self.references.is_empty() {
            let mut refs = vec![];
            for (name, label) in [
                ("focus", Category::Focus),
                ("family", Category::Family),
                ("flexible", Category::Flexible),
                ("firm", Category::Firm),
            ] {
                refs.extend(
                    examples
                        .iter()
                        .filter(|(k, _)| *k == name)
                        .map(|(_, s)| (label, *s)),
                );
            }
            let mut batches = std::collections::BTreeMap::new();
            for (cat, text) in refs {
                let len = self
                    .tokens
                    .encode(text.to_lowercase(), false)
                    .map_err(|_| anyhow::anyhow!("Invalid signed example"))?
                    .len()
                    .max(8)
                    .next_power_of_two();
                batches
                    .entry(len)
                    .or_insert_with(Vec::new)
                    .push((cat, text));
            }
            for batch in batches.values() {
                let texts = batch.iter().map(|(_, s)| *s).collect::<Vec<_>>();
                let vectors = self.features(&texts)?;
                self.references
                    .extend(batch.iter().map(|(k, _)| *k).zip(vectors));
            }
        }
        let v = self.features(&[title])?.pop().context("No model result")?;
        let mut similarities = [f32::NEG_INFINITY; 4];
        for (score, label) in similarities.iter_mut().zip(model::activity::CATEGORIES) {
            for (_, f) in self.references.iter().filter(|(c, _)| *c == label) {
                let similarity = f.iter().zip(&v).map(|(a, b)| a * b).sum::<f32>() * 0.5;
                if !similarity.is_finite() {
                    return Ok(Category::Unknown);
                }
                *score = score.max(similarity);
            }
        }
        Ok(select(&evidence, similarities))
    }
}
// Soft matching uses both the complete title and activity evidence. Reject
// weak similarity, a competing category or a near tie. The embedding model
// never emits text and cannot promote a suggestion to a calendar change.
fn select(evidence: &model::activity::Evidence, similarities: [f32; 4]) -> Category {
    if !similarities.iter().all(|s| s.is_finite()) {
        return Category::Unknown;
    }
    let mut scores = [(0.0, Category::Unknown, 0.0); 4];
    for (i, label) in model::activity::CATEGORIES.iter().enumerate() {
        scores[i] = (
            similarities[i] + 0.32 * evidence.overlap[i],
            *label,
            similarities[i],
        );
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (first, kind, support) = scores[0];
    if kind == evidence.best() && support >= 0.25 && first - scores[1].0 >= 0.05 {
        kind
    } else {
        Category::Unknown
    }
}

pub(super) fn serve(dir: &Path) -> Result<Value> {
    let mut worker = Local::load(dir)?;
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    loop {
        let mut buf = Vec::new();
        if input.by_ref().take(3200).read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        ensure!(buf.ends_with(b"\n"), "Invalid model packet");
        let title: String = serde_json::from_slice(&buf)?;
        let result = worker.classify(&title)?;
        serde_json::to_writer(&mut out, &result)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weak_conflicting_and_invalid_vectors_abstain() {
        let evidence = model::activity::evidence("Deep work on optics")
            .unwrap()
            .unwrap();
        assert_eq!(select(&evidence, [0.42, 0.75, 0.46, 0.41]), Category::Focus);
        for scores in [
            [0.; 4],
            [0.98, 0.44, 0.2, 0.2],
            [0.8, 0.49, 0.45, 0.2],
            [0.3, f32::NAN, 0.3, 0.4],
        ] {
            assert_eq!(select(&evidence, scores), Category::Unknown);
        }
    }

    #[test]
    fn device_recommendation_requires_memory_processor_and_disk() {
        let memory = Some(4 * 1024 * 1024 * 1024);
        assert!(recommend(memory, 2, true));
        assert!(!recommend(memory, 1, true));
        assert!(!recommend(None, 4, true));
        assert!(!recommend(memory, 8, false));
    }
    #[test]
    fn pinned_manifest_and_ranges() {
        verify_manifest(MANIFEST).unwrap();
        assert!(verify_manifest(b"arbitrary manifest").is_err());
        assert_eq!(FILES.iter().map(|v| v.1).sum::<u64>(), SIZE);
        assert!(range_ok("bytes 8-63/64", 8, 63, 64));
        assert!(!range_ok("bytes 0-63/64", 8, 63, 64));
        assert!(!trusted(
            &"https://huggingface.co.invalid/test".parse().unwrap()
        ));
        assert!(trusted(
            &"https://cas-bridge.xethub.hf.co/content".parse().unwrap()
        ));
    }
    #[test]
    fn interrupted_pack_never_activates_or_removes_other_data() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join(FOLDER);
        fs::create_dir(&root)?;
        fs::write(root.join("tokenizer.json.part"), b"partial")?;
        fs::write(t.path().join("other"), b"kept")?;
        assert_eq!(received(&root)?, 7);
        assert!(!complete(&root));
        assert!(checked(&root.join("tokenizer.json.part"), 7, WEIGHTS).is_err());
        clear(t.path())?;
        assert_eq!(fs::read(t.path().join("other"))?, b"kept");
        Ok(())
    }
}
