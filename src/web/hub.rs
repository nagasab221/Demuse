//! Hugging Face: finding models, and what versions there are of one.

use super::http::{Address, Session};
use super::{Entry, Trouble};
use crate::net::Patience;
use serde_json::Value;

/// More files than this aren't listed.
const MOST: usize = 20_000;

/// A model, a dataset or a space, or a folder in one.
#[derive(Clone, PartialEq, Debug)]
pub struct Repo {
    /// `models`, `datasets` or `spaces`.
    pub kind: &'static str,
    /// Its owner and name.
    pub id: String,
    pub rev: String,
    /// The folder that's meant, or nothing for all of it.
    pub path: String,
}

/// Reads a link to a whole model or the like, or to a folder in one.
pub fn place(link: &str) -> Option<Repo> {
    let a = Address::parse(link)?;
    if !matches!(a.url.host.as_str(), "huggingface.co" | "hf.co" | "www.huggingface.co") {
        return None;
    }
    let mut parts = a.url.path.split(['?', '#']).next()?.split('/').filter(|p| !p.is_empty()).peekable();
    let kind = match *parts.peek()? {
        "datasets" => "datasets",
        "spaces" => "spaces",
        _ => "models",
    };
    if kind != "models" {
        parts.next();
    }
    let (owner, name) = (parts.next()?, parts.next()?);
    let good = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    let pages = ["api", "blog", "chat", "collections", "docs", "enterprise", "join", "learn", "login", "models", "new", "organizations", "papers", "posts", "pricing", "settings", "tasks"];
    if !good(owner) || !good(name) || pages.contains(&owner) {
        return None;
    }
    let (rev, path) = match parts.next() {
        None => ("main".into(), String::new()),
        Some("tree") => (parts.next().unwrap_or("main").into(), super::http::decode(&parts.collect::<Vec<_>>().join("/"))),
        // Discussions and the like are about all of it, single files aren't.
        Some("blob" | "resolve" | "raw") => return None,
        Some(_) => ("main".into(), String::new()),
    };
    Some(Repo { kind, id: format!("{owner}/{name}"), rev, path })
}

/// The page about a file has the file itself next to it.
pub fn direct(link: &str) -> Option<String> {
    let (host, rest) = link.split_once("://")?.1.split_once('/')?;
    let (repo, file) = rest.split_once("/blob/").filter(|_| matches!(host, "huggingface.co" | "hf.co" | "www.huggingface.co"))?;
    (repo.split('/').count() <= 3).then(|| format!("https://huggingface.co/{repo}/resolve/{file}"))
}

impl Repo {
    pub fn link(&self) -> String {
        let kind = if self.kind == "models" { String::new() } else { format!("{}/", self.kind) };
        format!("https://huggingface.co/{kind}{}", self.id)
    }

    pub fn name(&self) -> &str {
        self.id.rsplit('/').next().unwrap_or(&self.id)
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub path: String,
    pub size: u64,
}

/// One thing to choose: a file, or several that belong together.
#[derive(Clone, PartialEq, Debug)]
pub struct Version {
    pub name: String,
    pub files: Vec<usize>,
    pub size: u64,
    /// Goes with another one, and does nothing alone.
    pub extra: bool,
}

#[derive(Clone, Debug)]
pub struct About {
    pub repo: Repo,
    /// Only for those who accepted its terms.
    pub gated: bool,
    pub files: Vec<Item>,
    pub versions: Vec<Version>,
    /// The one most people want.
    pub usual: Option<usize>,
}

impl About {
    /// These files as downloads, without folders that hold all of them.
    pub fn entries(&self, files: &[usize]) -> Vec<Entry> {
        let mut all: Vec<Vec<&str>> = files.iter().filter_map(|i| self.files.get(*i)).map(|f| f.path.split('/').collect()).collect();
        while all.first().is_some_and(|f| f.len() > 1 && all.iter().all(|o| o.len() > 1 && o[0] == f[0])) {
            all.iter_mut().for_each(|f| { f.remove(0); });
        }
        files.iter().filter_map(|i| self.files.get(*i)).zip(all).map(|(f, mut path)| Entry {
            link: format!("{}/resolve/{}/{}", self.repo.link(), self.repo.rev, encode(&f.path)),
            name: path.pop().unwrap_or_default().into(),
            path: path.into_iter().map(String::from).collect(),
            known: Some(f.size),
            ..Default::default()
        }).collect()
    }
}

pub fn encode(path: &str) -> String {
    path.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn ask(s: &Session, link: &str, p: Patience) -> Result<Value, Trouble> {
    match s.page(link, 64 << 20, p)? {
        (200, _, text) => serde_json::from_str(&text).map_err(|_| Trouble::Passing("Hugging Face's answer makes no sense".into(), None)),
        // It says the same about what's private and what isn't there.
        (401 | 403, ..) => Err(Trouble::Login),
        (404, ..) => Err(Trouble::Final("There's no such page on Hugging Face".into())),
        (429, ..) => Err(Trouble::Passing("Hugging Face asks to slow down".into(), None)),
        (n, ..) => Err(Trouble::Passing(format!("Hugging Face answered with error {n}"), None)),
    }
}

/// What's in one.
pub fn about(s: &Session, repo: &Repo, p: Patience) -> Result<About, Trouble> {
    let v = ask(s, &format!("https://huggingface.co/api/{}/{}/revision/{}?blobs=true", repo.kind, repo.id, repo.rev), p)?;
    Ok(read(repo, &v))
}

fn read(repo: &Repo, v: &Value) -> About {
    let inside = |p: &str| repo.path.is_empty() || p.strip_prefix(repo.path.as_str()).is_some_and(|r| r.starts_with('/'));
    let mut repo = repo.clone();
    // It may have moved.
    if let Some(id) = v["id"].as_str().filter(|i| i.split('/').count() == 2) {
        repo.id = id.into();
    }
    let files: Vec<Item> = v["siblings"].as_array().into_iter().flatten()
        .filter_map(|f| Some(Item { path: f["rfilename"].as_str()?.into(), size: f["size"].as_u64().unwrap_or(0) }))
        // Only means something to git.
        .filter(|f| inside(&f.path) && !f.path.ends_with(".gitattributes") && !f.path.split('/').any(|p| p == ".." || p.is_empty()))
        .take(MOST).collect();
    let versions = versions(&files);
    let usual = ["Q4_K_M", "UD-Q4_K_M", "Q4_K_XL", "UD-Q4_K_XL", "Q4_K_S", "Q4_0"].iter().find_map(|q| versions.iter().position(|v| v.name.eq_ignore_ascii_case(q) && !v.extra))
        .or_else(|| (!files.iter().any(|f| gguf(&f.path)) || versions.len() == 1).then_some(0).filter(|_| !versions.is_empty()));
    About { repo, gated: !matches!(v["gated"], Value::Null | Value::Bool(false)), files, versions, usual }
}

fn gguf(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".gguf")
}

/// `x-00001-of-00003` is one of three.
fn whole(stem: &str) -> &str {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let cut = || {
        let (a, n) = stem.rsplit_once("-of-")?;
        let (a, i) = a.rsplit_once('-')?;
        (digits(n) && digits(i)).then_some(a)
    };
    cut().unwrap_or(stem)
}

/// How strongly it's packed, as the end of its name says.
fn packed(stem: &str) -> Option<&str> {
    let is = |t: &str| {
        let t = t.to_ascii_uppercase();
        let q = t.trim_start_matches(['I', 'T']).strip_prefix('Q').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
        q || matches!(t.as_str(), "F16" | "F32" | "BF16" | "FP16" | "FP32")
    };
    let mut at = None;
    let mut from = 0;
    for t in stem.split_inclusive(['-', '.']) {
        if is(t.trim_end_matches(['-', '.'])) {
            at = Some(from);
        }
        from += t.len();
    }
    let at = at?;
    Some(&stem[if stem[..at].ends_with("UD-") { at - 3 } else { at }..])
}

/// The choices there are: one for each file with weights, those in several
/// parts as one, and everything together.
fn versions(files: &[Item]) -> Vec<Version> {
    let any = files.iter().any(|f| gguf(&f.path));
    let mut out: Vec<(&str, Version)> = vec![];
    for (i, f) in files.iter().enumerate() {
        let Some((stem, end)) = f.path.rsplit_once('.') else { continue };
        let end = end.to_ascii_lowercase();
        if any && end != "gguf" || !any && (!["safetensors", "ckpt", "pt", "pth", "bin", "onnx"].contains(&end.as_str()) || f.size < 1 << 20) {
            continue;
        }
        let key = whole(stem);
        if let Some((_, v)) = out.iter_mut().find(|(k, v)| *k == key && files[v.files[0]].path.to_ascii_lowercase().ends_with(&end)) {
            v.files.push(i);
            v.size += f.size;
            continue;
        }
        let name = key.rsplit('/').next().unwrap_or(key);
        let low = name.to_ascii_lowercase();
        let extra = any && ["mmproj", "mtp", "imatrix"].iter().any(|k| low.starts_with(k));
        let name = if any { packed(name).filter(|_| !extra).unwrap_or(name).to_string() } else { format!("{key}.{end}") };
        out.push((key, Version { name, files: vec![i], size: f.size, extra }));
    }
    // Different models may be packed the same way.
    let names: Vec<String> = out.iter().map(|v| v.1.name.clone()).collect();
    for (k, v) in &mut out {
        if names.iter().filter(|n| **n == v.name).count() > 1 {
            v.name = k.to_string();
        }
    }
    let mut out: Vec<Version> = out.into_iter().map(|v| v.1).collect();
    out.sort_by(|a, b| (a.extra, a.size, &a.name).cmp(&(b.extra, b.size, &b.name)));
    if !files.is_empty() && !(out.len() == 1 && files.len() == 1) {
        let all = Version { name: "Everything".into(), files: (0..files.len()).collect(), size: files.iter().map(|f| f.size).sum(), extra: false };
        if any { out.push(all) } else { out.insert(0, all) }
    }
    out
}

/// One that was found.
#[derive(Clone, PartialEq, Debug)]
pub struct Model {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    pub gated: bool,
}

/// Models with these words in their names, or what's popular right now.
pub fn find(s: &Session, words: &str, only_gguf: bool, p: Patience) -> Result<Vec<Model>, Trouble> {
    let words = words.trim();
    let sort = if words.is_empty() { "trendingScore" } else { "downloads" };
    let mut link = format!("https://huggingface.co/api/models?limit=60&sort={sort}&direction=-1&search={}", encode(words).replace('/', "%2F"));
    for k in ["downloads", "likes", "gated"] {
        link += &format!("&expand%5B%5D={k}");
    }
    if only_gguf {
        link += "&filter=gguf";
    }
    Ok(ask(s, &link, p)?.as_array().into_iter().flatten().filter_map(|m| Some(Model {
        id: m["id"].as_str()?.into(),
        downloads: m["downloads"].as_u64().unwrap_or(0),
        likes: m["likes"].as_u64().unwrap_or(0),
        gated: !matches!(m["gated"], Value::Null | Value::Bool(false)),
    })).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_links() {
        let r = |l: &str| place(l).map(|r| (r.kind, r.id, r.rev, r.path));
        let is = |kind, id: &str, rev: &str, path: &str| Some((kind, id.to_string(), rev.to_string(), path.to_string()));
        assert_eq!(r("https://huggingface.co/a/b-GGUF"), is("models", "a/b-GGUF", "main", ""));
        assert_eq!(r("https://hf.co/a/b?x=1"), is("models", "a/b", "main", ""));
        assert_eq!(r("https://huggingface.co/a/b/discussions/4"), is("models", "a/b", "main", ""));
        assert_eq!(r("https://huggingface.co/datasets/a/b/tree/v2/x%20y/z"), is("datasets", "a/b", "v2", "x y/z"));
        for l in ["https://huggingface.co/docs/hub", "https://huggingface.co/a", "https://huggingface.co/a/b/resolve/main/c.gguf", "https://example.com/a/b"] {
            assert_eq!(r(l), None, "{l}");
        }
        assert_eq!(direct("https://huggingface.co/a/b/blob/main/c/d.gguf").as_deref(), Some("https://huggingface.co/a/b/resolve/main/c/d.gguf"));
        assert_eq!(direct("https://github.com/a/b/blob/main/c"), None);
    }

    fn see(files: &[(&str, u64)]) -> About {
        let v = json!({"id": "a/M", "gated": "manual", "siblings": files.iter().map(|f| json!({"rfilename": f.0, "size": f.1})).collect::<Vec<_>>()});
        read(&Repo { kind: "models", id: "a/m".into(), rev: "main".into(), path: String::new() }, &v)
    }

    #[test]
    fn sorts_out_the_versions() {
        let a = see(&[(".gitattributes", 1), ("BF16/M-3.8-BF16-00001-of-00002.gguf", 50), ("BF16/M-3.8-BF16-00002-of-00002.gguf", 5), ("M-3.8-UD-Q4_K_M.gguf", 16), ("M-3.8-IQ2_XXS.gguf", 7), ("mmproj-F16.gguf", 1), ("README.md", 1)]);
        assert_eq!(a.versions.iter().map(|v| (v.name.as_str(), v.size, v.extra)).collect::<Vec<_>>(), [("IQ2_XXS", 7, false), ("UD-Q4_K_M", 16, false), ("BF16", 55, false), ("mmproj-F16", 1, true), ("Everything", 80, false)]);
        assert!(a.usual == Some(1) && a.gated && a.repo.id == "a/M");
        let e = a.entries(&a.versions[2].files);
        assert_eq!((e[1].name.as_str(), e[1].path.len(), e[1].known), ("M-3.8-BF16-00002-of-00002.gguf", 0, Some(5)));
        assert_eq!(e[0].link, "https://huggingface.co/a/M/resolve/main/BF16/M-3.8-BF16-00001-of-00002.gguf");
        assert_eq!(a.entries(&a.versions[4].files)[0].path, ["BF16"]);

        let a = see(&[("x-Q4_0.gguf", 1), ("y-Q4_0.gguf", 2)]);
        assert_eq!(a.versions[0].name, "x-Q4_0");
        let a = see(&[("config.json", 9), ("model.safetensors", 5 << 20), ("sub/model.safetensors", 6 << 20)]);
        assert_eq!(a.versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Everything", "model.safetensors", "sub/model.safetensors"]);
        assert_eq!(a.usual, Some(0));
        assert!(see(&[]).versions.is_empty());
    }
}
