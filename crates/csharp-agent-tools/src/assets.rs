//! Unity のテキスト形式のアセット（プレハブ、シーンなど）から、スクリプトへの参照を探す。
//!
//! アセットは `--- !u!<種類> &<番号>` で始まる塊の並び。スクリプトは、`.cs.meta` の GUID で指される。
//! 速く答えるため、アセットごとに、使うスクリプトの GUID とイベントのメソッド名だけを覚える。
//! 行を作るときは、当たったアセットだけを読み直す。

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use regex::bytes::Regex;
use serde::Deserialize;

use crate::format::{Response, escape, header, row};
use crate::search::par_map;
use crate::tools::{Context, FileEntry};

type Guid = u128;

/// 開かないファイル。Unity のアセットではないと拡張子で分かる、数が多いか大きいもの。
/// ほかの拡張子は、先頭を読んで決める（パッケージが独自の拡張子を使うため）。
const SKIPPED: &[&str] = &[
    "cs",
    "meta",
    "asmdef",
    "asmref",
    "dll",
    "so",
    "a",
    "lib",
    "bundle",
    "aar",
    "jar",
    "java",
    "m",
    "mm",
    "h",
    "c",
    "cpp",
    "png",
    "jpg",
    "jpeg",
    "tga",
    "psd",
    "psb",
    "tif",
    "tiff",
    "exr",
    "hdr",
    "gif",
    "bmp",
    "svg",
    "fbx",
    "obj",
    "blend",
    "dae",
    "3ds",
    "max",
    "ma",
    "mb",
    "wav",
    "mp3",
    "ogg",
    "aif",
    "aiff",
    "flac",
    "mp4",
    "mov",
    "webm",
    "ttf",
    "otf",
    "ttc",
    "shader",
    "hlsl",
    "cginc",
    "glsl",
    "compute",
    "shadergraph",
    "shadersubgraph",
    "json",
    "xml",
    "txt",
    "md",
    "csv",
    "bytes",
    "html",
    "js",
    "css",
    "pdf",
    "zip",
    "uxml",
    "uss",
    "tss",
    "inputactions",
];
/// `.meta` の中にアニメーションのイベントを持つモデル。
const MODELS: &[&str] = &["fbx", "obj", "blend", "dae", "3ds", "max", "ma", "mb"];
/// テキスト形式なら必ず YAML になるアセット。YAML でなければ、読めないと知らせる。
const SERIALIZED: &[&str] = &[
    "prefab",
    "unity",
    "asset",
    "controller",
    "overridecontroller",
    "anim",
    "playable",
    "preset",
    "signal",
];
/// 設定にかかわらず Unity がバイナリで書くファイル。スクリプトは入らない。
const ALWAYS_BINARY: &[&str] = &["LightingData.asset", "OcclusionCullingData.asset"];
/// これより大きいファイルは、1 つずつ読む（同時に読むと、メモリを使いすぎる）。
const LARGE: u64 = 64 << 20;

/// 第2層のワーカーが返す、アセットの中で探すもの。
#[derive(Debug, Deserialize)]
pub struct AssetTarget {
    pub types: Vec<ScriptType>,
    /// イベントから呼ばれるメソッドの名前。None なら、スクリプトが付いている所を探す。
    pub method: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ScriptType {
    /// `Game.Outer+Inner` の形。
    pub name: String,
    /// GUID がこのクラスを指すファイル。GUID で指せないクラスでは空。
    pub files: Vec<String>,
}

/// 調べられなかったもの。使っている場所が漏れうるので、必ず知らせる。
#[derive(Debug, Default)]
pub struct Missed {
    /// バイナリ形式のアセット。
    pub binary: Vec<String>,
    /// 開けなかったファイルと、リンクのフォルダ。
    pub unreadable: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Found {
    pub rows: Vec<String>,
    pub missed: Missed,
}

pub struct Used {
    /// 聞かれたファイルのうち、アセットが GUID で参照しているもの。
    pub files: Vec<String>,
    /// アセットが名前で参照しているクラス。
    pub names: Vec<String>,
    /// 聞かれたファイルのうち、GUID が分からないもの。
    pub without_guid: Vec<String>,
    pub missed: Missed,
}

struct Scan {
    /// パスの順。
    assets: Vec<(PathBuf, Arc<Indexed>)>,
    missed: Missed,
}

struct Indexed {
    modified: Option<SystemTime>,
    len: u64,
    content: Content,
}

enum Content {
    /// Unity のアセットではない。
    Other,
    Binary,
    Unreadable,
    Text {
        scripts: Vec<Guid>,
        /// GUID を書かずに名前で参照しているクラス。
        names: Vec<String>,
        events: Vec<String>,
    },
}

#[derive(Default)]
pub struct AssetIndex {
    entries: Mutex<HashMap<PathBuf, Arc<Indexed>>>,
}

impl AssetIndex {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Arc<Indexed>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock()
            .values()
            .filter(|i| matches!(i.content, Content::Text { .. }))
            .count()
    }
}

/// 項目を同時に処理する。大きいファイルのものは、1 つずつ処理する。順番は変わる。
fn par_by_size<T: Sync, R: Send>(
    items: Vec<T>,
    len: impl Fn(&T) -> u64,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<(T, R)> {
    let (large, small): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| len(i) > LARGE);
    let done = par_map(&small, &f);
    let mut out: Vec<_> = small.into_iter().zip(done).collect();
    out.extend(large.into_iter().map(|i| {
        let r = f(&i);
        (i, r)
    }));
    out
}

/// 使っている場所を探すフォルダ。
const SEARCHED: &[&str] = &["Assets", "Packages"];

/// `scripts` を使っている場所を探すフォルダ。パッケージは、ほかのパッケージのスクリプトを使える。
fn folders_using(scripts: &[String]) -> &'static [&'static str] {
    let is_in_package = |f: &String| {
        f.split('/')
            .next()
            .is_some_and(|top| top.eq_ignore_ascii_case("Packages"))
    };
    match scripts.iter().any(is_in_package) {
        true => &["Assets", "Packages", "Library/PackageCache"],
        false => SEARCHED,
    }
}

/// `scripts` を使っている場所を探す .cs。
pub fn sources(ctx: &Context, scripts: &[String], missed: &mut Missed) -> Vec<String> {
    let (mut files, mut unreadable) = (Vec::new(), Vec::new());
    for dir in folders_using(scripts) {
        let dir = ctx.guard.root().join(dir);
        collect(&dir, &|n| extension(n) == "cs", &mut files, &mut unreadable);
    }
    missed
        .unreadable
        .extend(unreadable.iter().map(|p| ctx.guard.display(p)));
    let mut paths: Vec<_> = files.iter().map(|f| ctx.guard.display(&f.path)).collect();
    paths.sort();
    paths
}

/// `folders` のアセット。変わったファイルだけを読み直す。
fn indexed(ctx: &Context, folders: &[&str]) -> Scan {
    let (mut files, mut unreadable) = (Vec::new(), Vec::new());
    let folders: Vec<_> = folders.iter().map(|f| ctx.guard.root().join(f)).collect();
    for dir in &folders {
        collect(dir, &may_hold_references, &mut files, &mut unreadable);
    }
    // 終わるまで持つ。同時に呼ばれたときに、同じファイルをそれぞれが読まないようにするため
    let mut known = ctx.assets.lock();
    let get = |f: &FileEntry| match known.get(&f.path) {
        Some(i) if i.modified.is_some() && i.modified == f.modified && i.len == f.len => {
            Some(i.clone())
        }
        _ => Some(Arc::new(Indexed {
            modified: f.modified,
            len: f.len,
            content: read_content(&f.path)?,
        })),
    };
    let mut assets: Vec<_> = par_by_size(files, |f| f.len, get)
        .into_iter()
        .filter_map(|(f, i)| Some((f.path, i?)))
        .collect();
    assets.sort_by_cached_key(|(p, _)| ctx.guard.display(p).to_lowercase());
    // 今回見なかったフォルダの分は残す
    known.retain(|p, _| !folders.iter().any(|f| p.starts_with(f)));
    // 開けなかったファイルは覚えない。次は開けるかもしれないので、読み直す
    known.extend(
        assets
            .iter()
            .filter(|(_, i)| !matches!(i.content, Content::Unreadable))
            .cloned(),
    );
    drop(known);
    let paths = |wanted: fn(&Content) -> bool| {
        assets
            .iter()
            .filter(move |(_, i)| wanted(&i.content))
            .map(|(p, _)| ctx.guard.display(p))
    };
    let missed = Missed {
        binary: paths(|c| matches!(c, Content::Binary)).collect(),
        unreadable: unreadable
            .iter()
            .map(|p| ctx.guard.display(p))
            .chain(paths(|c| matches!(c, Content::Unreadable)))
            .collect(),
    };
    Scan { assets, missed }
}

/// 名前が `accept` に合うファイル。Unity が取り込まないフォルダ（`.` で始まる、`~` で終わる）は見ない。
/// `bin` や `Temp` は、この中では Unity が取り込む普通のフォルダなので、`Context::files_under` は使えない。
/// リンクの先はルートの外のことがあるので読まず、`unreadable` に入れる。
fn collect(
    dir: &Path,
    accept: &dyn Fn(&str) -> bool,
    out: &mut Vec<FileEntry>,
    unreadable: &mut Vec<PathBuf>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != ErrorKind::NotFound {
                unreadable.push(dir.to_path_buf());
            }
            return;
        }
    };
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = e.file_type() else { continue };
        if name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        if kind.is_dir() {
            collect(&e.path(), accept, out, unreadable);
        } else if kind.is_symlink() {
            if e.path().is_dir() || accept(&name) {
                unreadable.push(e.path());
            }
        } else if kind.is_file() && accept(&name) {
            let meta = e.metadata().ok();
            out.push(FileEntry {
                path: e.path(),
                len: meta.as_ref().map_or(0, |m| m.len()),
                modified: meta.and_then(|m| m.modified().ok()),
            });
        }
    }
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(String::new(), |(_, e)| e.to_ascii_lowercase())
}

fn is_model_meta(name: &str) -> bool {
    name.strip_suffix(".meta")
        .is_some_and(|n| MODELS.contains(&extension(n).as_str()))
}

fn may_hold_references(name: &str) -> bool {
    (is_model_meta(name) || !SKIPPED.contains(&extension(name).as_str()))
        && !ALWAYS_BINARY.contains(&name)
}

/// 一覧を作ったあとに消えたファイルでは None。
fn read_content(path: &Path) -> Option<Content> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let failed = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => None,
        _ => Some(Content::Unreadable),
    };
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) => return failed(e),
    };
    let mut bytes = Vec::new();
    if !is_model_meta(&name) {
        if let Err(e) = (&mut file).take(5).read_to_end(&mut bytes) {
            return failed(e);
        }
        if bytes != b"%YAML" {
            let known = SERIALIZED.contains(&extension(&name).as_str());
            return Some(match known && !bytes.is_empty() {
                true => Content::Binary,
                false => Content::Other,
            });
        }
    }
    if let Err(e) = file.read_to_end(&mut bytes) {
        return failed(e);
    }
    // 長い `{fileID: ..., guid: ...}` は、途中で改行されることがある
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u)fileID: 11500000,\s+guid: ([0-9a-f]{32})|(?:m_MethodName|functionName): ([^\r\n]+)|m_MethodName\r?\n\s+value: ([^\r\n]+)|m_Script: \{fileID: 0\}\r?\n(?:  [^\r\n]*\r?\n){0,4}?  m_EditorClassIdentifier: ([^\r\n]+)").expect("valid pattern")
    });
    let (mut scripts, mut names, mut events) = (HashSet::new(), HashSet::new(), HashSet::new());
    for c in REFERENCE.captures_iter(&bytes) {
        if let Some(g) = c.get(1) {
            scripts.extend(parse_guid(g.as_bytes()));
        } else if let Some(m) = c.get(2).or(c.get(3)) {
            events.insert(scalar(&String::from_utf8_lossy(m.as_bytes())));
        } else if let Some(n) = c.get(4) {
            names.insert(class_of(&String::from_utf8_lossy(n.as_bytes())));
        }
    }
    names.remove("");
    events.remove("");
    Some(Content::Text {
        scripts: scripts.into_iter().collect(),
        names: names.into_iter().collect(),
        events: events.into_iter().collect(),
    })
}

/// `m_EditorClassIdentifier` のクラスを `Game.Outer+Inner` の形にする。
/// 書き方は `アセンブリ::Game.Outer/Inner` と `アセンブリ:Game:Outer/Inner` の 2 つがある。
fn class_of(identifier: &str) -> String {
    let name = scalar(identifier);
    let class = match name.split_once("::") {
        Some((_, class)) => class.to_string(),
        None => match name.split(':').collect::<Vec<_>>()[..] {
            [_, namespace, class] => format!("{namespace}.{class}"),
            _ => name.rsplit(':').next().unwrap_or(&name).to_string(),
        },
    };
    class.replace('/', "+")
}

fn parse_guid(hex: &[u8]) -> Option<Guid> {
    Guid::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
}

/// `.cs` の GUID。
fn guid_of(ctx: &Context, script: &str) -> Option<Guid> {
    let meta = std::fs::read_to_string(ctx.guard.root().join(format!("{script}.meta"))).ok()?;
    let guid = meta.lines().find_map(|l| l.strip_prefix("guid: "))?;
    parse_guid(guid.trim().as_bytes())
}

/// YAML の 1 行の値。引用符を外し、`\u65E5` の形の文字を戻す。
fn scalar(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(s) = raw.strip_prefix('\'') {
        return s.strip_suffix('\'').unwrap_or(s).replace("''", "'");
    }
    let Some(s) = raw.strip_prefix('"') else {
        return raw.to_string();
    };
    // JSON の文字列と同じ書き方になる（`\x` は使わない）。戻せなければ、そのまま出す
    serde_json::from_str(raw).unwrap_or_else(|_| s.strip_suffix('"').unwrap_or(s).to_string())
}

/// `files` のうち、アセットが参照しているスクリプト。
pub fn used_scripts(ctx: &Context, files: &[String]) -> Used {
    let scan = indexed(ctx, folders_using(files));
    let (mut guids, mut names) = (HashSet::<Guid>::new(), HashSet::new());
    for (_, i) in &scan.assets {
        if let Content::Text {
            scripts, names: n, ..
        } = &i.content
        {
            guids.extend(scripts);
            names.extend(n);
        }
    }
    let mut used = Used {
        files: Vec::new(),
        names: names.into_iter().cloned().collect(),
        without_guid: Vec::new(),
        missed: Missed::default(),
    };
    for (file, guid) in files.iter().zip(par_map(files, |f| guid_of(ctx, f))) {
        match guid {
            Some(g) if guids.contains(&g) => used.files.push(file.clone()),
            Some(_) => {}
            None => used.without_guid.push(file.clone()),
        }
    }
    used.missed = scan.missed;
    used
}

/// 調べられなかったものを知らせる。
pub fn missed_headers(res: &mut Response, missed: &Missed) {
    let mut tell = |kind: &str, code: &str, paths: &[String], note: &str| {
        let mut seen = HashSet::new();
        let paths: Vec<&str> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| seen.insert(*p))
            .collect();
        if !paths.is_empty() {
            let shown = paths[..paths.len().min(3)].join(", ");
            res.header(header(
                kind,
                code,
                &[
                    ("count", paths.len().to_string()),
                    ("paths", shown),
                    ("note", note.to_string()),
                ],
            ));
        }
    };
    tell(
        "NOTE",
        "ASSETS_NOT_READ",
        &missed.binary,
        "not saved as text, so scripts used there are not known",
    );
    tell(
        "WARN",
        "ASSETS_UNREADABLE",
        &missed.unreadable,
        "missing, could not be opened, or behind a link; uses of scripts there are not known",
    );
}

/// `target` を使うアセットの行。1 つのアセットを 1 行にする。
pub fn find(ctx: &Context, target: &AssetTarget) -> Found {
    let mut scan = indexed(ctx, SEARCHED);
    let mut wanted = Wanted::default();
    for t in &target.types {
        wanted.names.insert(&t.name);
        for f in &t.files {
            match guid_of(ctx, f) {
                Some(g) => {
                    wanted.guids.insert(g);
                }
                None => scan.missed.unreadable.push(format!("{f}.meta")),
            }
        }
    }
    let matched: Vec<_> = scan
        .assets
        .iter()
        .filter(|(_, i)| match (&i.content, &target.method) {
            (Content::Text { events, .. }, Some(m)) => events.contains(m),
            (Content::Text { scripts, names, .. }, None) => {
                scripts.iter().any(|g| wanted.guids.contains(g))
                    || names.iter().any(|n| wanted.names.contains(n.as_str()))
            }
            _ => false,
        })
        .enumerate()
        .collect();
    let build = |p: &PathBuf| {
        let text = match std::fs::read(p) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            // 索引では当たっている。場所だけが分からない
            Err(_) => {
                return Some(row(&[
                    &format!("[ASSET] {}", escape(&ctx.guard.display(p))),
                    "-",
                ]));
            }
        };
        let mut uses = match &target.method {
            Some(m) => events_in(&text, m, &wanted),
            None => components_in(&text, &wanted),
        };
        // 名前と相手が分かるものを先に出す
        uses.sort_by_key(|u| (u.detail.len(), u.place == "-"));
        let mut cols = vec![format!("[ASSET] {}", escape(&ctx.guard.display(p)))];
        let first = uses.first()?;
        cols.push(escape(&first.place));
        cols.extend(first.detail.iter().map(|d| escape(d)));
        if uses.len() > 1 {
            cols.push(format!("+{} more", uses.len() - 1));
        }
        Some(row(&cols.iter().map(String::as_str).collect::<Vec<_>>()))
    };
    let mut rows = par_by_size(matched, |(_, (_, i))| i.len, |(_, (p, _))| build(p));
    rows.sort_by_key(|((at, _), _)| *at);
    Found {
        rows: rows.into_iter().filter_map(|(_, r)| r).collect(),
        missed: scan.missed,
    }
}

/// 探すクラス。
#[derive(Default)]
struct Wanted<'a> {
    guids: HashSet<Guid>,
    names: HashSet<&'a str>,
}

impl Wanted<'_> {
    /// 塊のスクリプトが探すクラスか。スクリプトの塊でなければ None。
    fn is_script_of(&self, b: &Block) -> Option<bool> {
        if let Some(guid) = b.script() {
            return Some(self.guids.contains(&guid));
        }
        let identifier = b.field("m_EditorClassIdentifier")?;
        (!identifier.is_empty()).then(|| self.names.contains(class_of(identifier).as_str()))
    }
}

/// アセットの中で使っている所。
struct Use {
    place: String,
    detail: Vec<String>,
}

/// `--- !u!<種類> &<番号>` から次の塊までの行。
struct Block<'a> {
    kind: u32,
    id: i64,
    body: &'a str,
}

impl<'a> Block<'a> {
    /// 塊の直下の値。
    fn field(&self, name: &str) -> Option<&'a str> {
        self.body.lines().find_map(|l| {
            l.strip_prefix("  ")?
                .strip_prefix(name)?
                .strip_prefix(':')
                .map(str::trim)
        })
    }

    fn id_of(&self, name: &str) -> Option<i64> {
        file_id(self.field(name)?).filter(|&id| id != 0)
    }

    fn script(&self) -> Option<Guid> {
        let (_, guid) = self.field("m_Script")?.split_once("guid: ")?;
        parse_guid(guid.get(..32)?.as_bytes())
    }

    /// プレハブの上書きの (対象と項目, 値)。
    fn overrides(&self) -> Vec<(&'a str, &'a str, String)> {
        let (mut target, mut path) = ("", "");
        let mut out = Vec::new();
        for l in self.body.lines().map(str::trim_start) {
            if let Some(t) = l.strip_prefix("- target: ") {
                (target, path) = (t, "");
            } else if let Some(p) = l.strip_prefix("propertyPath: ") {
                path = p.trim_end();
            } else if let Some(v) = l.strip_prefix("value:") {
                out.push((target, path, scalar(v)));
            }
        }
        out
    }
}

/// `{fileID: 123}` の番号。
fn file_id(value: &str) -> Option<i64> {
    let (_, rest) = value.split_once("fileID: ")?;
    let end = rest
        .find(|c: char| c != '-' && !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

struct Blocks<'a> {
    all: Vec<Block<'a>>,
    by_id: HashMap<i64, usize>,
    /// GameObject の番号から、その Transform。
    transforms: HashMap<i64, usize>,
}

impl<'a> Blocks<'a> {
    fn parse(text: &'a str) -> Self {
        let mut all = Vec::new();
        for part in text.split("\n--- !u!").skip(1) {
            let (head, body) = part.split_once('\n').unwrap_or((part, ""));
            let mut words = head.split_whitespace();
            let kind = words.next().and_then(|w| w.parse().ok());
            let id = words.next().and_then(|w| w.strip_prefix('&')?.parse().ok());
            if let (Some(kind), Some(id)) = (kind, id) {
                all.push(Block { kind, id, body });
            }
        }
        let by_id = all.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
        let transforms = all
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b.kind, 4 | 224))
            .filter_map(|(i, b)| Some((b.id_of("m_GameObject")?, i)))
            .collect();
        Self {
            all,
            by_id,
            transforms,
        }
    }

    fn get(&self, id: i64) -> Option<&Block<'a>> {
        self.by_id.get(&id).map(|&i| &self.all[i])
    }

    /// スクリプトがある場所。GameObject の親子の名前、プレハブの実体の名前、`.asset` の名前のどれか。
    fn place(&self, b: &Block) -> String {
        let object = b.id_of("m_GameObject").and_then(|id| self.get(id));
        if let Some(path) = object.and_then(|o| self.object_path(o)) {
            return format!("GameObject={path}");
        }
        let instance = object.unwrap_or(b).id_of("m_PrefabInstance");
        if let Some(name) = instance
            .and_then(|id| self.get(id))
            .and_then(|i| i.overrides().into_iter().find(|(_, p, _)| *p == "m_Name"))
        {
            return format!("PrefabInstance={}", name.2);
        }
        match b.field("m_Name").map(scalar) {
            Some(name) if !name.is_empty() => format!("name={name}"),
            _ => "-".to_string(),
        }
    }

    /// `Enemy/Body` の形。親がこのファイルにないときは、分かるところまで。
    fn object_path(&self, object: &Block) -> Option<String> {
        let mut names = vec![scalar(object.field("m_Name")?)];
        let mut at = self.transforms.get(&object.id).map(|&i| &self.all[i]);
        // 壊れたファイルで親子が輪になっていても終わらせる
        for _ in 0..64 {
            let parent = at
                .and_then(|t| t.id_of("m_Father"))
                .and_then(|id| self.get(id));
            let Some(name) = parent
                .and_then(|p| self.get(p.id_of("m_GameObject")?))
                .and_then(|o| o.field("m_Name"))
            else {
                break;
            };
            names.push(scalar(name));
            at = parent;
        }
        names.reverse();
        Some(names.join("/"))
    }
}

fn components_in(text: &str, wanted: &Wanted) -> Vec<Use> {
    let blocks = Blocks::parse(text);
    let mut uses: Vec<Use> = blocks
        .all
        .iter()
        .filter(|b| wanted.is_script_of(b) == Some(true))
        .map(|b| Use {
            place: blocks.place(b),
            detail: Vec::new(),
        })
        .collect();
    if uses.is_empty() {
        // スクリプトを付けずに参照している(プリセットなど)
        uses.push(Use {
            place: "-".to_string(),
            detail: Vec::new(),
        });
    }
    uses
}

fn events_in(text: &str, method: &str, wanted: &Wanted) -> Vec<Use> {
    let blocks = Blocks::parse(text);
    // 相手の型。違うなら None、分からなければ Some(false)
    let by_name = |name: &str| match name.split(',').next().unwrap_or("").trim() {
        "" => Some(false),
        n => wanted.names.contains(n).then_some(true),
    };
    let use_of = |place: String, known: bool| {
        let mut detail = vec![format!("UnityEvent={method}")];
        if !known {
            detail.push("target=?".to_string());
        }
        Use { place, detail }
    };
    let mut uses = Vec::new();
    for b in &blocks.all {
        let (mut target, mut type_name) = (None, String::new());
        for l in b.body.lines().map(|l| l.trim_start_matches([' ', '-'])) {
            if let Some(v) = l.strip_prefix("m_Target: ") {
                // 別のファイルの相手には guid が付く。長いと途中で改行されて、括弧が閉じない
                let here = v.trim_end().ends_with('}') && !v.contains("guid:");
                (target, type_name) = (file_id(v).filter(|_| here), String::new());
            } else if let Some(v) = l.strip_prefix("m_TargetAssemblyTypeName: ") {
                type_name = scalar(v);
            } else if let Some(v) = l.strip_prefix("m_MethodName: ")
                && scalar(v) == method
            {
                let script = target.and_then(|id| blocks.get(id));
                let known = match script.and_then(|b| wanted.is_script_of(b)) {
                    Some(is_wanted) => is_wanted.then_some(true),
                    None => by_name(&type_name),
                };
                uses.extend(known.map(|k| use_of(blocks.place(b), k)));
            }
        }
        if b.kind == 1001 {
            let overrides = b.overrides();
            for (target, path, value) in &overrides {
                let Some(call) = path.strip_suffix("m_MethodName") else {
                    continue;
                };
                if value != method {
                    continue;
                }
                let name = overrides.iter().find(|(t, p, _)| {
                    t == target && p.strip_suffix("m_TargetAssemblyTypeName") == Some(call)
                });
                let known = by_name(name.map_or("", |(_, _, v)| v));
                uses.extend(known.map(|k| use_of(blocks.place(b), k)));
            }
        }
    }
    let animated = text.lines().filter(|l| {
        l.trim_start_matches([' ', '-'])
            .strip_prefix("functionName: ")
            .is_some_and(|v| scalar(v) == method)
    });
    uses.extend(animated.map(|_| Use {
        place: "-".to_string(),
        detail: vec![
            format!("AnimationEvent={method}"),
            "matched by name".to_string(),
        ],
    }));
    uses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PathGuard;
    use crate::workspace::Workspace;
    use std::fs;

    const ENEMY: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "ffffffffffffffffffffffffffffffff";

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Context) {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("ProjectSettings")).unwrap();
        fs::write(d.path().join("ProjectSettings/ProjectVersion.txt"), "").unwrap();
        write(d.path(), "Assets/Enemy.cs.meta", &meta(ENEMY));
        write(d.path(), "Assets/Other.cs.meta", &meta(OTHER));
        for (p, s) in files {
            write(d.path(), p, s);
        }
        let guard = PathGuard::new(d.path(), &[PathBuf::from("Assets")], false).unwrap();
        let workspace = Workspace::load(guard.root(), None);
        (d, Context::new(guard, workspace))
    }

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn meta(guid: &str) -> String {
        format!("fileFormatVersion: 2\nguid: {guid}\nMonoImporter:\n  executionOrder: 0\n")
    }

    const HEAD: &str = "%YAML 1.1\n%TAG !u! tag:unity3d.com,2011:\n";

    /// 親 `root` の下の `name` に、`guid` のスクリプトを付けたオブジェクト。番号は `n` から使う。
    fn object(n: i64, root: &str, name: &str, guid: &str, extra: &str) -> String {
        let (r, t, g, u, c) = (n, n + 1, n + 2, n + 3, n + 4);
        format!(
            "--- !u!1 &{r}\nGameObject:\n  m_Component:\n  - component: {{fileID: {t}}}\n  m_Name: {root}\n\
             --- !u!4 &{t}\nTransform:\n  m_GameObject: {{fileID: {r}}}\n  m_Father: {{fileID: 0}}\n\
             --- !u!1 &{g}\nGameObject:\n  m_Name: {name}\n\
             --- !u!224 &{u}\nRectTransform:\n  m_GameObject: {{fileID: {g}}}\n  m_Father: {{fileID: {t}}}\n\
             --- !u!114 &{c}\nMonoBehaviour:\n  m_GameObject: {{fileID: {g}}}\n  m_Script: {{fileID: 11500000, guid: {guid}, type: 3}}\n  m_Name: \n{extra}"
        )
    }

    fn call(target: i64, type_name: &str, method: &str) -> String {
        format!(
            "  m_OnClick:\n    m_PersistentCalls:\n      m_Calls:\n      - m_Target: {{fileID: {target}}}\n        m_TargetAssemblyTypeName: {type_name}\n        m_MethodName: {method}\n        m_Mode: 1\n"
        )
    }

    fn target(method: Option<&str>) -> AssetTarget {
        AssetTarget {
            types: vec![ScriptType {
                name: "Game.Enemy".to_string(),
                files: vec!["Assets/Enemy.cs".to_string()],
            }],
            method: method.map(str::to_string),
        }
    }

    fn rows(ctx: &Context, method: Option<&str>) -> Vec<String> {
        find(ctx, &target(method)).rows
    }

    #[test]
    fn a_script_is_found_with_the_path_of_its_object() {
        let scene = HEAD.to_string()
            + &object(10, "Stage", "Body", ENEMY, "")
            + &object(20, "Stage", "Tail", ENEMY, "")
            + &object(30, "Stage", "Other", OTHER, "");
        let (_d, ctx) = project(&[
            ("Assets/Scenes/Main.unity", &scene),
            (
                "Packages/com.example.x/Boss.prefab",
                &(HEAD.to_string()
                    + &object(
                        10,
                        "\"\\u30DC\\u30B9 \\\"A\\\"\"",
                        "'It''s | me'",
                        ENEMY,
                        "",
                    )),
            ),
            (
                "Assets/Data/Slime.asset",
                &format!(
                    "{HEAD}--- !u!114 &11400000\nMonoBehaviour:\n  m_GameObject: {{fileID: 0}}\n  m_Script: {{fileID: 11500000, guid: {ENEMY}, type: 3}}\n  m_Name: Slime\n"
                ),
            ),
            (
                "Assets/Unrelated.prefab",
                &(HEAD.to_string() + &object(1, "A", "B", OTHER, "")),
            ),
        ]);
        assert_eq!(
            rows(&ctx, None),
            [
                "[ASSET] Assets/Data/Slime.asset | name=Slime",
                "[ASSET] Assets/Scenes/Main.unity | GameObject=Stage/Body | +1 more",
                "[ASSET] Packages/com.example.x/Boss.prefab | GameObject=ボス \"A\"/It's \\| me",
            ]
        );
    }

    #[test]
    fn a_script_on_a_prefab_instance_is_found_with_the_name_of_the_instance() {
        let scene = format!(
            "{HEAD}--- !u!1001 &50\nPrefabInstance:\n  m_Modification:\n    m_Modifications:\n    - target: {{fileID: 7, guid: {OTHER},\n        type: 3}}\n      propertyPath: m_Name\n      value: Enemy (1)\n      objectReference: {{fileID: 0}}\n  m_SourcePrefab: {{fileID: 100100000, guid: {OTHER}, type: 3}}\n\
             --- !u!1 &51 stripped\nGameObject:\n  m_PrefabInstance: {{fileID: 50}}\n\
             --- !u!114 &52\nMonoBehaviour:\n  m_GameObject: {{fileID: 51}}\n  m_Script: {{fileID: 11500000, guid: {ENEMY}, type: 3}}\n"
        );
        let (_d, ctx) = project(&[("Assets/Main.unity", &scene)]);
        assert_eq!(
            rows(&ctx, None),
            ["[ASSET] Assets/Main.unity | PrefabInstance=Enemy (1)"]
        );
    }

    #[test]
    fn unity_events_are_narrowed_by_the_type_of_their_target() {
        let button = |extra: &str| HEAD.to_string() + &object(10, "Canvas", "Button", OTHER, extra);
        let on = |extra: String, guid| button(&extra) + &object(100, "Menu", "Logic", guid, "");
        let (_d, ctx) = project(&[
            // 相手のスクリプトが同じファイルにある
            ("Assets/A.unity", &on(call(104, "", "Hit"), ENEMY)),
            ("Assets/B.unity", &on(call(104, "", "Hit"), OTHER)),
            // 相手が同じファイルになければ、型の名前で決める
            (
                "Assets/C.unity",
                &button(&call(999, "Game.Enemy, Assembly-CSharp", "Hit")),
            ),
            (
                "Assets/D.unity",
                &button(&call(999, "Game.Other, Assembly-CSharp", "Hit")),
            ),
            ("Assets/E.unity", &button(&call(999, "", "Hit"))),
            ("Assets/F.unity", &button(&call(104, "", "HitAll"))),
            // プレハブの上書き
            (
                "Assets/G.unity",
                &format!(
                    "{HEAD}--- !u!1001 &50\nPrefabInstance:\n  m_Modification:\n    m_Modifications:\n    - target: {{fileID: 7, guid: {OTHER}, type: 3}}\n      propertyPath: m_OnClick.m_PersistentCalls.m_Calls.Array.data[0].m_MethodName\n      value: Hit\n      objectReference: {{fileID: 0}}\n    - target: {{fileID: 7, guid: {OTHER}, type: 3}}\n      propertyPath: m_OnClick.m_PersistentCalls.m_Calls.Array.data[0].m_TargetAssemblyTypeName\n      value: Game.Enemy, Assembly-CSharp\n      objectReference: {{fileID: 0}}\n    - target: {{fileID: 7, guid: {OTHER}, type: 3}}\n      propertyPath: m_OnClick.m_PersistentCalls.m_Calls.Array.data[1].m_MethodName\n      value: Hit\n      objectReference: {{fileID: 0}}\n    - target: {{fileID: 7, guid: {OTHER}, type: 3}}\n      propertyPath: m_OnClick.m_PersistentCalls.m_Calls.Array.data[1].m_TargetAssemblyTypeName\n      value: Game.Other, Assembly-CSharp\n      objectReference: {{fileID: 0}}\n"
                ),
            ),
        ]);
        assert_eq!(
            rows(&ctx, Some("Hit")),
            [
                "[ASSET] Assets/A.unity | GameObject=Canvas/Button | UnityEvent=Hit",
                "[ASSET] Assets/C.unity | GameObject=Canvas/Button | UnityEvent=Hit",
                "[ASSET] Assets/E.unity | GameObject=Canvas/Button | UnityEvent=Hit | target=?",
                "[ASSET] Assets/G.unity | - | UnityEvent=Hit",
            ]
        );
    }

    #[test]
    fn animation_events_match_by_name_also_in_model_importers() {
        let events = "  m_Events:\n  - time: 0.5\n    functionName: Hit\n    data: \n";
        let (_d, ctx) = project(&[
            (
                "Assets/Run.anim",
                &format!("{HEAD}--- !u!74 &7400000\nAnimationClip:\n  m_Name: Run\n{events}"),
            ),
            (
                "Assets/Hero.fbx.meta",
                &format!(
                    "fileFormatVersion: 2\nguid: {OTHER}\nModelImporter:\n  animations:\n    clipAnimations:\n    - name: Jump\n      events:\n      - time: 0.1\n        functionName: Hit\n"
                ),
            ),
        ]);
        assert_eq!(
            rows(&ctx, Some("Hit")),
            [
                "[ASSET] Assets/Hero.fbx.meta | - | AnimationEvent=Hit | matched by name",
                "[ASSET] Assets/Run.anim | - | AnimationEvent=Hit | matched by name",
            ]
        );
        assert!(rows(&ctx, Some("Hi")).is_empty());
    }

    #[test]
    fn reads_every_yaml_asset_and_counts_the_binary_ones() {
        let prefab = HEAD.to_string() + &object(1, "A", "B", ENEMY, "");
        let (_d, ctx) = project(&[
            ("Assets/Custom.myasset", &prefab),
            ("Assets/Temp/InTemp.prefab", &prefab),
            ("Assets/Broken.png", &prefab),
            ("Assets/Notes.custom", "not an asset"),
            ("Assets/Binary.asset", "\0\0\0\0"),
            ("Assets/Empty.asset", ""),
            // Unity がいつもバイナリで書く。スクリプトは入らない
            ("Assets/Main/LightingData.asset", "\0\0\0\0"),
            ("Assets/Samples~/S.prefab", &prefab),
            ("Assets/.hidden/H.prefab", &prefab),
            ("Library/PackageCache/com.example.y@1.0.0/Y.prefab", &prefab),
        ]);
        let found = find(&ctx, &target(None));
        assert_eq!(
            found.rows,
            [
                "[ASSET] Assets/Custom.myasset | GameObject=A/B",
                "[ASSET] Assets/Temp/InTemp.prefab | GameObject=A/B",
            ]
        );
        assert_eq!(found.missed.binary, ["Assets/Binary.asset"]);
    }

    #[test]
    fn answers_from_the_current_files() {
        let with = |guid| HEAD.to_string() + &object(1, "A", "B", guid, "");
        let (d, ctx) = project(&[("Assets/A.prefab", &with(ENEMY))]);
        assert_eq!(rows(&ctx, None).len(), 1);
        write(d.path(), "Assets/A.prefab", &(with(OTHER) + "\n"));
        write(d.path(), "Assets/B.prefab", &with(ENEMY));
        assert_eq!(
            rows(&ctx, None),
            ["[ASSET] Assets/B.prefab | GameObject=A/B"]
        );
        fs::remove_file(d.path().join("Assets/B.prefab")).unwrap();
        assert!(rows(&ctx, None).is_empty());
        assert_eq!(ctx.assets.len(), 1);
    }

    #[test]
    fn scripts_used_by_any_asset() {
        let (_d, ctx) = project(&[
            // m_Script でない参照(プリセットなど)も数える
            (
                "Assets/A.preset",
                &format!(
                    "{HEAD}--- !u!181963792 &2655988077585873504\nPreset:\n  m_TargetType:\n    m_ManagedTypePPtr: {{fileID: 11500000, guid: {ENEMY},\n      type: 3}}\n"
                ),
            ),
            ("Assets/NoMeta.cs", ""),
        ]);
        let files = ["Assets/Enemy.cs", "Assets/Other.cs", "Assets/NoMeta.cs"].map(str::to_string);
        let used = used_scripts(&ctx, &files);
        assert_eq!(used.files, ["Assets/Enemy.cs"]);
        assert!(used.missed.binary.is_empty());
        assert_eq!(rows(&ctx, None), ["[ASSET] Assets/A.preset | -"]);
    }

    /// GUID で指せないスクリプト(ファイルと名前が違うクラスなど)を、Unity は名前で書く。
    #[test]
    fn scripts_saved_by_name_are_found() {
        let block = |id: i64, class: &str| {
            format!(
                "--- !u!114 &{id}\nMonoBehaviour:\n  m_GameObject: {{fileID: 0}}\n  m_Script: {{fileID: 0}}\n  m_Name: N{id}\n  m_EditorClassIdentifier: {class}\n"
            )
        };
        let (_d, ctx) = project(&[
            (
                "Assets/A.asset",
                &(HEAD.to_string() + &block(1, "Game::Game.Other") + &block(2, "Game::Game.Enemy")),
            ),
            (
                "Assets/B.asset",
                &(HEAD.to_string()
                    + &block(3, "Game:Game:Outer/Inner")
                    + &block(4, "Game::Plain")
                    // クラスの名前が空のもの
                    + &block(5, "'::'")),
            ),
        ]);
        assert_eq!(rows(&ctx, None), ["[ASSET] Assets/A.asset | name=N2"]);
        let nested = AssetTarget {
            types: vec![ScriptType {
                name: "Game.Outer+Inner".to_string(),
                files: Vec::new(),
            }],
            method: None,
        };
        assert_eq!(
            find(&ctx, &nested).rows,
            ["[ASSET] Assets/B.asset | name=N3"]
        );
        let mut names = used_scripts(&ctx, &[]).names;
        names.sort();
        assert_eq!(
            names,
            ["Game.Enemy", "Game.Other", "Game.Outer+Inner", "Plain"]
        );
    }

    /// `.asset` の主オブジェクトの番号はどれも同じなので、番号だけで探すと別のファイルの相手を取り違える。
    #[test]
    fn a_target_in_another_asset_is_not_looked_up_in_this_file() {
        let asset = |guid: &str, target: &str, class: &str| {
            format!(
                "{HEAD}--- !u!114 &11400000\nMonoBehaviour:\n  m_Script: {{fileID: 11500000, guid: {guid}, type: 3}}\n  m_Name: X\n  e:\n    m_PersistentCalls:\n      m_Calls:\n      - m_Target: {target}\n        m_TargetAssemblyTypeName: {class}, Game\n        m_MethodName: Hit\n"
            )
        };
        let same_line = format!("{{fileID: 11400000, guid: {OTHER}, type: 2}}");
        let folded = format!("{{fileID: 11400000,\n          guid: {OTHER}, type: 2}}");
        let (_d, ctx) = project(&[
            ("Assets/A.asset", &asset(OTHER, &same_line, "Game.Enemy")),
            ("Assets/B.asset", &asset(OTHER, &folded, "Game.Enemy")),
            ("Assets/C.asset", &asset(ENEMY, &same_line, "Game.Other")),
            ("Assets/D.asset", &asset(ENEMY, &folded, "Game.Other")),
        ]);
        assert_eq!(
            rows(&ctx, Some("Hit")),
            [
                "[ASSET] Assets/A.asset | name=X | UnityEvent=Hit",
                "[ASSET] Assets/B.asset | name=X | UnityEvent=Hit",
            ]
        );
    }

    /// 開けないファイルにする。戻り値を捨てると、元に戻る。
    fn lock_file(path: &Path) -> impl Drop + use<> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            struct Locked(#[allow(dead_code)] fs::File);
            impl Drop for Locked {
                fn drop(&mut self) {}
            }
            Locked(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(path)
                    .unwrap(),
            )
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            struct Locked(PathBuf);
            impl Drop for Locked {
                fn drop(&mut self) {
                    fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644)).unwrap();
                }
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            Locked(path.to_path_buf())
        }
    }

    #[test]
    fn an_asset_that_cannot_be_opened_is_reported_and_read_again_later() {
        let prefab = HEAD.to_string() + &object(1, "A", "B", ENEMY, "");
        let (d, ctx) = project(&[("Assets/A.prefab", &prefab)]);
        let locked = lock_file(&d.path().join("Assets/A.prefab"));
        let found = find(&ctx, &target(None));
        assert!(found.rows.is_empty());
        assert_eq!(found.missed.unreadable, ["Assets/A.prefab"]);
        drop(locked);
        let found = find(&ctx, &target(None));
        assert_eq!(found.rows.len(), 1);
        assert!(found.missed.unreadable.is_empty());
    }

    #[test]
    fn folders_behind_links_are_reported() {
        let (d, ctx) = project(&[]);
        let shared = tempfile::tempdir().unwrap();
        write(shared.path(), "S.prefab", HEAD);
        let link = d.path().join("Assets").join("Shared");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(shared.path())
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(shared.path(), &link).is_ok();
        assert!(made);
        assert_eq!(
            find(&ctx, &target(None)).missed.unreadable,
            ["Assets/Shared"]
        );
    }

    #[test]
    fn a_script_without_a_meta_file_is_reported() {
        let (d, ctx) = project(&[]);
        fs::remove_file(d.path().join("Assets/Enemy.cs.meta")).unwrap();
        assert_eq!(
            find(&ctx, &target(None)).missed.unreadable,
            ["Assets/Enemy.cs.meta"]
        );
        let files = ["Assets/Enemy.cs", "Assets/Other.cs"].map(str::to_string);
        assert_eq!(used_scripts(&ctx, &files).without_guid, ["Assets/Enemy.cs"]);
    }

    /// 一覧を作ったあとに消えたファイル。覚えると、同じ日時と大きさで戻ったときに読まない。
    #[test]
    fn a_file_that_is_gone_has_no_content() {
        let (d, _ctx) = project(&[]);
        assert!(read_content(&d.path().join("Assets/Gone.prefab")).is_none());
    }

    #[test]
    fn a_path_that_was_missed_twice_is_counted_once() {
        let mut res = Response::with_limit(10);
        let missed = Missed {
            binary: Vec::new(),
            unreadable: ["Assets/B", "Assets/A", "Assets/B"]
                .map(str::to_string)
                .into(),
        };
        missed_headers(&mut res, &missed);
        let out = res.render();
        assert!(
            out.contains("count=2 paths=\"Assets/B, Assets/A\""),
            "{out}"
        );
    }

    /// 並べて呼ばれても、覚えたものを使う。
    #[test]
    fn calls_at_the_same_time_share_the_index() {
        let prefab = HEAD.to_string() + &object(1, "A", "B", ENEMY, "");
        let names: Vec<String> = (0..50).map(|i| format!("Assets/{i}.prefab")).collect();
        let files: Vec<(&str, &str)> = names
            .iter()
            .map(|n| (n.as_str(), prefab.as_str()))
            .collect();
        let (_d, ctx) = project(&files);
        let first = indexed(&ctx, SEARCHED).assets;
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    start.wait();
                    for ((_, a), (_, b)) in first.iter().zip(indexed(&ctx, SEARCHED).assets) {
                        assert!(Arc::ptr_eq(a, &b));
                    }
                });
            }
        });
    }
}
