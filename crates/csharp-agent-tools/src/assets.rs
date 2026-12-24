//! Unity のテキスト形式のアセット（プレハブ、シーンなど）から、スクリプトへの参照を探す。
//!
//! アセットは `--- !u!<種類> &<番号>` で始まる塊の並び。スクリプトは、`.cs.meta` の GUID で指される。
//! 速く答えるため、アセットごとに、使うスクリプトの GUID とイベントのメソッド名だけを覚える。
//! 行を作るときは、当たったアセットだけを読み直す。

use std::collections::{HashMap, HashSet};
use std::io::Read;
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
    pub name: String,
    /// GUID がこのクラスを指すファイル。
    pub files: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Found {
    pub rows: Vec<String>,
    /// バイナリ形式なので読めなかったアセット。
    pub not_read: Vec<String>,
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
    Text {
        scripts: Vec<Guid>,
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

/// `Assets/` と `Packages/` のアセット（パスの順）。変わったファイルだけを読み直す。
fn indexed(ctx: &Context) -> Vec<(PathBuf, Arc<Indexed>)> {
    let mut files = Vec::new();
    for dir in ["Assets", "Packages"] {
        collect(&ctx.guard.root().join(dir), &mut files);
    }
    let known = std::mem::take(&mut *ctx.assets.lock());
    let get = |f: &FileEntry| match known.get(&f.path) {
        Some(i) if i.modified.is_some() && i.modified == f.modified && i.len == f.len => i.clone(),
        _ => Arc::new(Indexed {
            modified: f.modified,
            len: f.len,
            content: read_content(&f.path),
        }),
    };
    let (large, small): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.len > LARGE);
    let mut out: Vec<_> = small
        .iter()
        .zip(par_map(&small, get))
        .map(|(f, i)| (f.path.clone(), i))
        .collect();
    out.extend(large.iter().map(|f| (f.path.clone(), get(f))));
    out.sort_by_cached_key(|(p, _)| ctx.guard.display(p).to_lowercase());
    *ctx.assets.lock() = out.iter().cloned().collect();
    out
}

/// Unity が取り込まないフォルダ（`.` で始まる、`~` で終わる）と、リンクの先は見ない。
fn collect(dir: &Path, out: &mut Vec<FileEntry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = e.file_type() else { continue };
        if name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        if kind.is_dir() {
            collect(&e.path(), out);
        } else if kind.is_file() && may_hold_references(&name) {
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

fn read_content(path: &Path) -> Content {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Ok(mut file) = std::fs::File::open(path) else {
        return Content::Other;
    };
    let mut bytes = Vec::new();
    if !is_model_meta(&name) {
        let head = (&mut file).take(5).read_to_end(&mut bytes);
        if head.is_err() || bytes != b"%YAML" {
            let known = SERIALIZED.contains(&extension(&name).as_str());
            return match known && !bytes.is_empty() {
                true => Content::Binary,
                false => Content::Other,
            };
        }
    }
    if file.read_to_end(&mut bytes).is_err() {
        return Content::Other;
    }
    // 長い `{fileID: ..., guid: ...}` は、途中で改行されることがある
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u)fileID: 11500000,\s+guid: ([0-9a-f]{32})|(?:m_MethodName|functionName): ([^\r\n]+)|m_MethodName\r?\n\s+value: ([^\r\n]+)").expect("valid pattern")
    });
    let (mut scripts, mut events) = (HashSet::new(), HashSet::new());
    for c in REFERENCE.captures_iter(&bytes) {
        if let Some(g) = c.get(1) {
            scripts.extend(parse_guid(g.as_bytes()));
        } else if let Some(m) = c.get(2).or(c.get(3)) {
            events.insert(scalar(&String::from_utf8_lossy(m.as_bytes())));
        }
    }
    events.remove("");
    Content::Text {
        scripts: scripts.into_iter().collect(),
        events: events.into_iter().collect(),
    }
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

/// `files` のうち、アセットが参照しているスクリプトと、読めなかったアセット。
pub fn used_scripts(ctx: &Context, files: &[String]) -> (Vec<String>, Vec<String>) {
    let assets = indexed(ctx);
    let used: HashSet<Guid> = assets
        .iter()
        .filter_map(|(_, i)| match &i.content {
            Content::Text { scripts, .. } => Some(scripts),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let guids = par_map(files, |f| guid_of(ctx, f));
    let used = files
        .iter()
        .zip(guids)
        .filter(|(_, g)| g.is_some_and(|g| used.contains(&g)))
        .map(|(f, _)| f.clone())
        .collect();
    (used, not_read(ctx, &assets))
}

fn not_read(ctx: &Context, assets: &[(PathBuf, Arc<Indexed>)]) -> Vec<String> {
    assets
        .iter()
        .filter(|(_, i)| matches!(i.content, Content::Binary))
        .map(|(p, _)| ctx.guard.display(p))
        .collect()
}

/// 読めなかったアセットを知らせる。
pub fn not_read_header(res: &mut Response, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    res.header(header(
        "NOTE",
        "ASSETS_NOT_READ",
        &[
            ("count", paths.len().to_string()),
            ("paths", paths[..paths.len().min(3)].join(", ")),
            (
                "note",
                "not saved as text, so scripts used there are not known".to_string(),
            ),
        ],
    ));
}

/// `target` を使うアセットの行。1 つのアセットを 1 行にする。
pub fn find(ctx: &Context, target: &AssetTarget) -> Found {
    let guids: HashSet<Guid> = target
        .types
        .iter()
        .flat_map(|t| &t.files)
        .filter_map(|f| guid_of(ctx, f))
        .collect();
    let assets = indexed(ctx);
    let matched: Vec<&PathBuf> = assets
        .iter()
        .filter(|(_, i)| match (&i.content, &target.method) {
            (Content::Text { events, .. }, Some(m)) => events.contains(m),
            (Content::Text { scripts, .. }, None) => scripts.iter().any(|g| guids.contains(g)),
            _ => false,
        })
        .map(|(p, _)| p)
        .collect();
    let rows = par_map(&matched, |p| {
        let text = String::from_utf8_lossy(&std::fs::read(p).ok()?).into_owned();
        let mut uses = match &target.method {
            Some(m) => events_in(&text, m, &guids, &target.types),
            None => components_in(&text, &guids),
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
    });
    Found {
        rows: rows.into_iter().flatten().collect(),
        not_read: not_read(ctx, &assets),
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

fn components_in(text: &str, guids: &HashSet<Guid>) -> Vec<Use> {
    let blocks = Blocks::parse(text);
    let mut uses: Vec<Use> = blocks
        .all
        .iter()
        .filter(|b| b.script().is_some_and(|g| guids.contains(&g)))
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

fn events_in(text: &str, method: &str, guids: &HashSet<Guid>, types: &[ScriptType]) -> Vec<Use> {
    let blocks = Blocks::parse(text);
    // 相手の型。違うなら None、分からなければ Some(false)
    let by_name = |name: &str| match name.split(',').next().unwrap_or("").trim() {
        "" => Some(false),
        n => types.iter().any(|t| t.name == n).then_some(true),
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
                (target, type_name) = (file_id(v), String::new());
            } else if let Some(v) = l.strip_prefix("m_TargetAssemblyTypeName: ") {
                type_name = scalar(v);
            } else if let Some(v) = l.strip_prefix("m_MethodName: ")
                && scalar(v) == method
            {
                let script = target.and_then(|id| blocks.get(id)).and_then(Block::script);
                let known = match script {
                    Some(g) => guids.contains(&g).then_some(true),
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
        assert_eq!(found.not_read, ["Assets/Binary.asset"]);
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
        let (used, not_read) = used_scripts(&ctx, &files);
        assert_eq!(used, ["Assets/Enemy.cs"]);
        assert!(not_read.is_empty());
        assert_eq!(rows(&ctx, None), ["[ASSET] Assets/A.preset | -"]);
    }
}
