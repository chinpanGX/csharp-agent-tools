# ツールリファレンス

すべてのツールはテキストを返します。一覧と検索のツールは 1 行に 1 エントリです。ただし、`get_symbol_body` は本文をそのまま複数行で返します。

## 共通の約束

### アンカー ID

型やメンバーを指す ID です。オーバーロード・`partial`・ネスト型を区別できます。

```text
<種類>:<完全修飾名(引数の型)>#<ハッシュ6桁>
M:Game.Player.Move(Vector2,float)#a3f91c
```

- 種類: `T`（型）/ `M`（メソッド・コンストラクタ・演算子）/ `P`（プロパティ・インデクサ）/ `F`（フィールド・enum 値）/ `E`（イベント）
- コンストラクタは `.ctor(...)`、静的コンストラクタは `.cctor()` の形になります。インデクサは `this[int]`、明示的なインターフェース実装は `IFoo.Bar()` の形になります
- 型名はソースの書き方のままです（名前解決はしません）
- ハッシュは宣言のテキストから作ります。宣言が変わるとハッシュも変わります。改行コードの違いでは変わりません。`edit_symbol` は、このハッシュを楽観ロックに使います

### 出力の形

- 列は ` | ` で区切ります。値の中の改行は `\n`、タブは空白、`|` は `\|` になります。そのため、一覧と検索の 1 エントリは必ず 1 行です
- 注意や問題があるときだけ、先頭に `[WARN:...]` や `[NOTE:...]` の行が付きます
- 件数が上限を超えると、末尾に次の 1 行が付きます

```text
... (+14 more items omitted; refine filter or raise limit)
```

### パス

パスはプロジェクトのルートからの相対パス（`Assets/Scripts/Player.cs`）で指定します。ルートの下の絶対パスも使えます。ルートの外は読めません。

検索と一覧では、次のフォルダを見ません。`Library/`、`Temp/`、`Logs/`、`obj/`、`bin/`、`UserSettings/`、`Builds/` です。ただし、`Library/PackageCache/` は検索の対象です。`.git/` などの隠しフォルダと、`Samples~` のように名前が `~` で終わるフォルダも見ません。シンボリックリンクのフォルダもたどりません。

ルートに `Assets/` と `ProjectSettings/ProjectVersion.txt` があれば、Unity のプロジェクトです。そうでなければ、.NET のプロジェクトとして扱います。.NET のプロジェクトでは、次の点が変わります([.NET 対応の計画](dotnet-plan.md))。

- 見ないフォルダは、どの深さの `bin/`、`obj/`、`node_modules/` と、`.` で始まる名前のフォルダです。Unity 用の `Library/`、`Temp/` などは見ます
- 結果はパスの順に並べます(`Assets/` を先にしません)
- 書き込める場所の既定はルート全体です。見ないフォルダの中は、どの深さでも書き込めません
- 第2層(`find_references`)のワーカーは、プロジェクトを `MSBuildWorkspace` で読みます。これは design-time build です。リポジトリの MSBuild のコードが動きます([注意](getting-started.md#net-のプロジェクトで使うとき))
- `find_references` の前に、ルートの中のファイルを列挙します。ファイルの監視が取りこぼした変更を確かめるためです。変わったファイルは、ワーカーに送ります

---

### 別のプロジェクトを読む(root)

`--allow-root` を付けて起動すると、次の 4 つのツールに `root` 引数が付きます。
`search_symbols`、`search_pattern`、`get_outline`、`get_symbol_body` です。

- `root` には、許可したフォルダか、その下のプロジェクトのフォルダを渡します。絶対パスで書いてください
- `path` と `path_glob` は、`root` のプロジェクトからの相対パスになります
- 渡したフォルダの下に Unity プロジェクトが 1 つだけあれば、それを選びます。選び方は、起動フォルダのときと同じです
- 許可していないフォルダは拒否します。許可したフォルダの中から外へのリンクも拒否します
- 読み取りだけです。`edit_symbol` と `find_references` では使えません
- .NET のプロジェクトでは、`#if` のシンボルを csproj から推測します
- csproj などが変わっていれば、次に読むときに開き直します
- 開いたままにするプロジェクトは 4 つまでです。それより多いと、次に読むときに解析し直します

### コミットを読む(rev)

次の 4 つのツールは、`rev` 引数を付けると、作業ツリーの代わりに git のコミットの内容で答えます。
`search_symbols`、`search_pattern`、`get_outline`、`get_symbol_body` です。チェックアウトしていないコミットをレビューするときに使います。

- `rev` には、コミットのハッシュ、ブランチ、タグ、`HEAD~1` などを渡します。範囲(`A..B`)は渡せません
- 答えの先頭に `[NOTE:COMMIT]` が付きます。`sha` は、読んだコミットのハッシュです
- `#if` は、今の csproj のシンボルで評価します。そのコミットの csproj は見ません
- `Library/PackageCache/` は git にないので、検索しません
- サブモジュールとシンボリックリンクの中は読みません。サブモジュールがあれば、`[NOTE:COMMIT]` の `submodules_not_read` に数が出ます。Git LFS のファイルは、中身の代わりにポインターを読みます
- ファイルの中身を 1 つでも取り出せなければ、答えを返さずエラーにします。ネットワークからは取得しません
- そのコミットに、プロジェクトのフォルダのファイルが 1 つもなければ、エラーにします
- `root` と一緒に使えます
- `git` のコマンドが要ります

## search_symbols

型・メンバーをプロジェクト全体から名前で探します。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `query` | （必須） | 名前です。大文字小文字は区別しません。部分一致で探します。`*` `?` を含めると、名前全体とのワイルドカード照合になります。たとえば `Play*` は前方一致です。途中に `Play` を含む名前には一致しません。`Player.Move` のように `.` を含めると、完全修飾名で探します。型引数と引数は無視します。そのため `Pool.Return` や `Player.Move(int)` でも一致します |
| `kind` | `all` | `all` / `type` / `method` / `property` / `field` / `event` |
| `path_glob` | すべての .cs | 対象ファイルの glob です（例: `Assets/Scripts/**`）。`\` 区切りや、ワイルドカードのないフォルダ名（`Assets/Scripts`）も使えます |
| `limit` | 50 | 最大件数（最大 200） |

並び順は、完全一致 → 前方一致 → 部分一致です。ワイルドカードの結果は、すべて同じ順位です。同じ順位の中では、`Assets/` → `Packages/` → `Library/PackageCache/` → その他の順に並べます。その次に、パス、行の順で並べます。

```text
Assets/Scripts/Player/PlayerController.cs:12 | T:Game.PlayerController#81b20e | public class PlayerController : MonoBehaviour
Assets/Scripts/Player/PlayerController.cs:45 | M:Game.PlayerController.Move(Vector2,float)#a3f91c | public void Move(Vector2 dir, float speed) [#if !DISABLE_INPUT]
```

起動直後に、裏ですべての .cs を解析します（MCP の応答は待たせません）。解析の結果はキャッシュします。キャッシュができる前の最初の検索は、キャッシュができるのを待ってから始まります。2 回目以降は、更新日時かサイズが変わったファイルだけを解析し直します。

## search_pattern

正規表現でファイルの行を探します（grep のような使い方）。文字列リテラル、コメント、宣言でないコードを探すときに使います。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `pattern` | （必須） | Rust の regex 構文の正規表現です。1 行ずつ照合します |
| `path_glob` | `**/*.cs` | 対象ファイルの glob です。`**/*.asmdef` などで .cs 以外も探せます |
| `case_sensitive` | false | 大文字小文字を区別するか |
| `context_lines` | 0 | 前後に付ける行数（最大 5） |
| `limit` | 50 | 一致した行の最大件数（最大 200） |

一致した行は `パス:行`、前後の行は `パス-行` で始まります。2 列目は、その行を含むメンバーのアンカーです（メンバーの外なら `-`）。

```text
Assets/Scripts/Enemy.cs-4 | - | {
Assets/Scripts/Enemy.cs:5 | M:Enemy.Update()#3c1d2e | // TODO: attack
Assets/Scripts/Enemy.cs-6 | - | Attack();
```

バイナリと UTF-16 のファイルは検索しません。16 MB を超えるファイルは読みません。その数を `[NOTE:FILES_SKIPPED]` で返します。長い行は、一致した場所を中心に 300 文字に切り詰めます。

## get_outline

ファイル、またはフォルダ内のすべての .cs の型とメンバーを一覧します。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `path` | （必須） | ファイルかフォルダ |
| `include_fields` | true | フィールドと enum 値を含めるか |
| `visibility` | `all` | `all` / `public` / `non_private` |
| `max_depth` | 3 | 型の入れ子の深さ（1 ならトップレベルの型だけ） |
| `limit` | 200 | 最大行数 |

```text
# Assets/Scripts/Player/PlayerController.cs (file_hash=c49d10a2)
L10-L120 | T:Game.PlayerController#81b20e | [RequireComponent(typeof(Rigidbody))] public class PlayerController : MonoBehaviour
  L12-L12 | F:Game.PlayerController.speed#2b7e10 | [SerializeField] private float speed
  L45-L71 | M:Game.PlayerController.Move(Vector2,float)#a3f91c | public void Move(Vector2 dir, float speed) [#if !DISABLE_INPUT]
```

- `file_hash` は `edit_symbol` の `add_usings` で使います
- 重要な属性（`[SerializeField]`、`[RequireComponent]`、`[MenuItem]` など）はシグネチャの前に付きます
- 親の型と同じ `#if` 注記は、メンバーでは繰り返しません

## get_symbol_body

1 つのファイルから、指定したメンバーや型の本文を返します。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `path` | （必須） | ファイル |
| `anchors` | （必須） | アンカーです（最大 10 個）。ファイル内で一意なら単純名（`Move`）や修飾名（`Player.Move`）でも構いません |
| `include_context` | false | ファイルの using と、対象を含む型のフィールドも返すか |

```text
# Assets/Scripts/Player/PlayerController.cs (file_hash=c49d10a2)
[CONTEXT:USINGS] UnityEngine, System.Collections
[CONTEXT:FIELDS] [SerializeField] private float speed; private Rigidbody rb
--- M:Game.PlayerController.Move(Vector2,float)#a3f91c [L45-L71] (hash=a3f91c) ---
    public void Move(Vector2 dir, float speed)
    {
        ...
    }
```

- 宣言が変わると、アンカーのハッシュは古くなります。その場合も、名前が同じなら今の本文を返します。新しいアンカーは `[WARN:ANCHOR_STALE ... current=...]` で知らせます
- 名前が複数に一致するアンカーや、見つからないアンカーがあるときは、ほかのアンカーの本文に `[WARN:ANCHOR_AMBIGUOUS]` / `[WARN:ANCHOR_NOT_FOUND]` を付けます。この行で候補を知らせます。1 つも見つからないときはエラーになります。エラーメッセージに候補が入ります
- 型名を、その型のコンストラクタより優先します

## edit_symbol

メンバー単位でコードを書き換えます。`--read-only` で起動したときは、ツールの一覧に出ません。

| 引数 | 必須 | 内容 |
| :--- | :--- | :--- |
| `path` | ○ | 書き換える .cs ファイル |
| `action` | ○ | 下の表のどれか |
| `anchor` | `add_usings` 以外 | 対象のアンカーです。ファイル内で一意なら単純名（`Move`）や修飾名（`Player.Move`）でも構いません |
| `expected_hash` | `add_usings` と、末尾に `#hash` のないアンカーのとき | 楽観ロックです。値は、アンカー末尾の 6 桁です（`add_usings` では `get_outline` の `file_hash`）。省くと、アンカーの末尾の `#hash` を使います |
| `new_code` | `delete_member` 以外 | 新しいコード |

| action | 内容 |
| :--- | :--- |
| `replace_body` | メソッドや型の `{ }` の中身を置き換えます。`new_code` には中の文だけを渡します（`{ }` ごと渡しても構いません）。式形式のメンバーや自動プロパティには使えません（`replace_member` を使います） |
| `replace_member` | 宣言全体（属性を含む）を置き換えます。`new_code` が `///` で始まるなら、古いドキュメントコメントも置き換えます。宣言の中に `#if` / `#endif` の行があると拒否します（`#if UNITY_EDITOR` で囲んだ属性など）。そのときは `replace_body` か、`delete_member` と `insert_*` の組み合わせを使います |
| `insert_after` | 宣言の後ろにメンバーを足します |
| `insert_before` | 宣言の前にメンバーを足します。足す位置は、ドキュメントコメントや属性の `#if` より前です |
| `delete_member` | 宣言を消します。直前の `///` と、属性だけを囲む `#if ... #endif` も一緒に消します |
| `add_usings` | using を足します。`new_code` は、名前空間を改行かカンマで区切ったものです。もうあるものは足しません |

成功すると 1 行を返します。

```text
OK | hash=f28c90 | file_hash=77a1bc04 | lines=L45-L71
```

- `hash` は、書き換えたあとの宣言のハッシュです。同じ宣言を続けて書き換えるときの `expected_hash` に使います。`replace_body` と `replace_member` で、宣言の名前と引数が変わらなかったときに返します
- 名前、種類、引数が変わったとき（`replace_member`）と、足したメンバー（`insert_after` / `insert_before`）は、`hash` の代わりに `new_anchor=M:Game.PlayerController.Move(Vector2)#f28c90` を返します
- `delete_member` は、消した行の範囲（`removed=L45-L71`）を返します。`add_usings` は、足した名前空間（`added=...`）を返します
- `file_hash` は、書き換えたあとのファイルのハッシュです（`add_usings` の `expected_hash` に使います）

### 書き込みの安全策

- 改行コード（CRLF / LF）と BOM は元のファイルのままです。`new_code` は宣言の位置に合わせてインデントし直します（タブのファイルではタブ）。複数行の文字列リテラルの中身は変えません
- `expected_hash` が今の宣言と違えば、書き込まずに最新のアンカーを返します
- 次のどれかに当てはまれば、ファイルを一切変えません
  - `new_code` 単体に構文エラーがあるとき、または `#if` / `#endif` の対応が取れていないとき
  - 置き換えた後のファイルで、構文エラーや `#if` の不整合が増えるとき
  - 読み込んでから書き込むまでの間に、ファイルが変わったとき
- 書き込める場所の既定は、Unity では `Assets/`、.NET ではルート全体です。`--allow-write` で指定したフォルダにも書き込めます。書き込めるのは .cs だけです。Unity では、`Library/`、`Temp/`、`.git/` などには書き込めません。.NET では、見ないフォルダには書き込めません。シンボリックリンク、読み取り専用のファイル、UTF-8 でないファイルも拒否します。読み取り専用のファイルは、バージョン管理でチェックアウトしていないファイルなどです
- 書き込みは 1 つずつ行います。まず、同じフォルダの一時ファイルに書きます。次に、元のファイルと置き換えます
- `int a, b;` のように、1 つの宣言に複数の名前があることがあります。消すか置き換えるとほかの名前も消えるときは、拒否します

構文チェックは tree-sitter による構文だけです。型の間違いや、存在しないメソッドの呼び出しは検出しません。まとまった書き換えのあとに、[`get_diagnostics`](#get_diagnostics) で確かめてください。

## find_references

シンボルへの参照を、Roslyn（第2層の C# ワーカー）でプロジェクト全体から探します。
ワーカーの入れ方は [インストールと登録](getting-started.md#ワーカーを入れるfind_references-を使うとき) を見てください。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `path` | （必須） | シンボルがあるファイル |
| `anchor` | | 対象のアンカーです。ファイル内で一意なら単純名も使えます |
| `line` / `column` | | `anchor` の代わりに位置で指定します。1 始まりです。列は UTF-16 のコード単位です |
| `kind` | `all` | `all` / `implementations`（実装・派生・オーバーライド）/ `calls` / `writes` |
| `limit` | 50 | 最大件数（最大 200） |
| `wait_for_ready_ms` | 2500 | 第2層の読み込みを待つ時間（最大 30000） |

```text
[NOTE:UNITY_IMPLICIT_REF symbol=PlayerController.speed reason="serialized field; its value may come from scenes, prefabs or assets"]
[NOTE:INACTIVE_MATCHES count=1 files=1 note="[INACTIVE] lines are in #if branches that are not compiled here; matched by name only, so some may be other symbols"]
[DEF] Assets/Scripts/Player/PlayerController.cs:14 | F:Game.PlayerController.speed#2b7e10 | [SerializeField] private float speed;
[WRITE] Assets/Scripts/Player/PlayerController.cs:30 | M:Game.PlayerController.Init(Config)#91aa02 | speed = config.DefaultSpeed;
[READ] Assets/Scripts/Player/PlayerController.cs:52 | M:Game.PlayerController.Move(Vector2,float)#a3f91c | var v = dir * speed;
[INACTIVE] Assets/Scripts/Player/PlayerController.cs:61 | T:Game.PlayerController#5d20ce | void Boost() => speed *= 2f;
```

- 種類は `DEF`（宣言）/ `READ` / `WRITE` / `CALL` / `IMPL`（実装など）/ `REF` です。`REF` は、型への参照、メソッドグループなどです。2 列目は、その行を含むメンバーのアンカーです
- 実装しているインターフェースのメンバーや、オーバーライド元・先への参照も含めます。同じインターフェースの別の実装への呼び出しは含めません
- Unity では、スクリプトを使うアセットを、参照のあとに `[ASSET]` として返します。詳しくは [Unity のアセットの参照](#unity-のアセットの参照) を見てください
- 無効な `#if` の中にある、名前が同じ行を、参照のあとに `[INACTIVE]` として返します。件数とファイルの数は `[NOTE:INACTIVE_MATCHES]` に入ります
  - 無効な `#if` の中は型を調べられません。名前だけで比べるので、別のシンボルの行も混ざります。`kind` を指定しても、この行の種類は分けられません
  - 探す範囲は、シンボルを使えるプロジェクトです。private のメンバーでは、定義したプロジェクトだけです。ローカル変数と引数では、宣言か参照があるファイルだけです
  - 実装しているインターフェースのメンバーと、オーバーライド元も、探す範囲に入れます。`kind` が `implementations` のときは、指定したシンボルだけの範囲で探します
  - ルートの外のファイルと、.NET の `obj/` の下のファイルの行は返しません。件数も知らせません
  - .NET の複数ターゲットでは、どのターゲットでも無効な行だけを返します
  - 名前を書かない参照は見つかりません。例: `new()`、`using` の別名
- Unity がリフレクションで呼ぶメソッド（`Update` など）や、Unity がシリアライズするフィールドには `[NOTE:UNITY_IMPLICIT_REF]` が付きます。シーンやプレハブからの参照はコードに現れないためです
- 参照 DLL が欠けているなど、読み込みが不完全なときは `[WARN:DEGRADED unresolved_refs=N]` が付きます
- 次のときは、`[STATUS:LOADING_FALLBACK layer=1 reason=...]` を付けます。そして、識別子が単語として現れる行を返します（`search_pattern` と同じ形式）。`reason` に理由が入ります
  - ワーカーがないとき、読み込みに失敗したとき、ワーカーが終了したとき
  - 読み込みが `wait_for_ready_ms` までに終わらないとき、またはワーカーが 30 秒以内に答えないとき
  - ファイルが、ワーカーの読み込んだプロジェクトにないとき。Unity が csproj に入れないパッケージなどです。その位置にシンボルが見つからないときも同じです
- インデクサは識別子で近似できないので、第2層が使えないときはエラーになります

### Unity のアセットの参照

プレハブ、シーン、`.asset` などのアセットは、スクリプトをファイルの GUID で指します。`find_references` は、GUID でアセットを探します。

```text
[NOTE:ASSET_MATCHES count=2]
[DEF] Assets/Scripts/Menu.cs:5 | T:Game.Menu#77b0e1 | public class Menu : MonoBehaviour
[ASSET] Assets/Prefabs/Menu.prefab | GameObject=Menu/Body
[ASSET] Assets/Scenes/Title.unity | GameObject=Canvas/Menu | +2 more
```

| 調べるシンボル | `kind` | 返すアセット |
| :--- | :--- | :--- |
| `MonoBehaviour` か `ScriptableObject` の派生クラス | `all` | そのクラスを使うアセット |
| そのクラスのメソッド（static でない、引数が 4 つ以下） | `all`、`calls` | `UnityEvent` かアニメーションのイベントが呼ぶアセット |
| そのクラスのプロパティ（公開の `set` がある） | `all`、`writes` | `UnityEvent` が値を入れるアセット |

- 1 つのアセットは 1 行です。最初の 1 か所だけを書きます。残りの数は `+2 more` の形で書きます
- 2 列目は、使っている場所です。分からないときは `-` です
  - `GameObject=` は、親から順に並べた名前です
  - `PrefabInstance=` は、シーンなどに置いたプレハブの名前です
  - `name=` は、`.asset` などの名前です
- `UnityEvent` は、相手の型でも絞ります。型が分からないものには `target=?` を付けます
- アニメーションのイベントは、相手の型が分かりません。メソッドの名前だけで探し、`matched by name` を付けます
- 探す範囲は、`Assets/` と `Packages/` の下です。`Library/PackageCache/` のアセットは探しません
- シンボリックリンクとジャンクションの中は探しません。リンクがあれば `[WARN:ASSETS_UNREADABLE]` で知らせます
- テキスト形式のアセットだけを読みます。Unity の **Asset Serialization** が `Force Text` なら、テキスト形式です
- ファイルの GUID は、ファイルと同じ名前のクラスのものとします。同じ名前のクラスがなければ、ファイルの中のすべてのクラスのものとします
  - 抽象クラスとジェネリックのクラスは、アセットに付きません。同じ名前でも、ファイルの中のすべてのクラスのものとします
  - GUID で指せないクラスは、Unity がアセットに名前で書きます。その名前でも探します
- 第1層の近似（`[STATUS:LOADING_FALLBACK]`）では、アセットを探しません

---

## get_type_info

ある位置の式の型と、名前や呼び出しの解決先を返します。第2層のワーカーが必要です。
`var` の型、LINQ の呼び出しがどの実装か、`?.` の左側が `UnityEngine.Object` の派生か、などを確かめるときに使います。

| 引数 | 必須 | 内容 |
| :--- | :--- | :--- |
| `path` | ○ | .cs ファイル |
| `line` | ○ | 行(1 始まり) |
| `column` | ○ | 列(1 始まり、UTF-16 のコード単位)。`find_references` と同じ数え方です |
| `wait_for_ready_ms` | | 読み込みを待つ時間(既定 2500、最大 30000) |

```
expression | Where
type | System.Collections.Generic.IEnumerable<int>
symbol | Method System.Linq.Enumerable.Where<int>(System.Collections.Generic.IEnumerable<int>, System.Func<int, bool>)
declared_in | System.Linq.Enumerable
defined_at | assembly System.Linq
```

- メソッドの名前の位置では、`type` は呼び出しの結果の型です。デリゲートの変数の位置では、変数の型です
- `?.`、`??`、`??=` の位置では、左側の式の型を返します
- `base_types` は、型の基底型です。近いものから順に並びます。型引数なら、制約のクラスとその基底型です
- `defined_at` は、ソースならパスと行です。DLL なら、アセンブリの名前です。場所は 10 件まで出します
- 解決できない名前では、`symbol` が `-` になり、`error` にコンパイラのエラーが出ます
- 型か基底型を解決できないときも、`error` に出ます。このとき、`base_types` は途中までです
- 複数のターゲットで答えが違うときは、答えごとに `projects` が付きます
- UTF-16 のファイルは調べられません。エラーにします
- 近似はしません。ワーカーがない、読み込み中、時間切れなどのときは、理由を付けてエラーにします

---

## get_diagnostics

ファイルかフォルダのコンパイルエラーを、ビルドせずに返します。第2層のワーカーが必要です。
まとまった書き換えのあとに呼びます。フォルダを指定すると、変えたメソッドを呼ぶ別のファイルのエラーも分かります。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `path` | （必須） | .cs ファイルか、フォルダ。ルートそのものは指定できません |
| `limit` | 50 | 最大件数（最大 200） |
| `wait_for_ready_ms` | 2500 | 第2層の読み込みを待つ時間（最大 30000） |

```text
[ERROR] Assets/Scripts/Player.cs:12:9 | CS1061 | 'Enemy' does not contain a definition for 'Hit' and no accessible extension method ...
[ERROR] Lib/Clock.cs:30:17 | CS0103 | The name 'TimeProvider' does not exist in the current context | projects=Lib(net48)
```

- 返すのはエラーだけです。コンパイラ、プロジェクトのアナライザー、ソースジェネレーターのエラーを返します。警告は返しません
- エラーがなければ `[NOTE:NO_ERRORS files=N]` を返します。`N` は、調べたファイルの数です
- `projects=` は、一部のプロジェクトかターゲットだけでエラーになるときに付きます
- 対象のファイルは、呼んだ時点のディスクの中身で調べます。対象の外のファイルの変更は、監視の通知が届くまで反映しません
- `#pragma warning disable` などで抑えたエラーは返しません
- 重大度の設定は、プロジェクトに合わせます
  - Unity では、csproj の `NoWarn`、`TreatWarningsAsErrors`、`WarningsAsErrors`、`WarningsNotAsErrors`、`CodeAnalysisRuleSet` を使います。`.editorconfig` は使いません。ruleset の中身の変更は、csproj を読み直すまで反映しません
  - .NET では、MSBuild が読んだ設定を使います。`.editorconfig` の変更はすぐ反映します。新しく足した `.editorconfig` は、プロジェクトを読み直すまで反映しません
- コンパイラがコードを出力するときだけに出すエラー（`CS4007` など）は返しません。確かめるには、ビルドしてください
- 近似はしません。ワーカーがない、読み込み中、30 秒以内に答えないなどのときは、理由を付けてエラーにします。どのプロジェクトにも入っていないファイルも同じです

## find_unused_scripts

アセットからもコードからも使われていない Unity のスクリプトを返します。ファイルは消しません。第2層のワーカーが必要です。.NET のプロジェクトでは、ツールの一覧に出ません。

| 引数 | 既定 | 内容 |
| :--- | :--- | :--- |
| `path` | `Assets` | 調べる .cs ファイルか、フォルダ。`Assets/` か `Packages/` の下だけを指定できます |
| `limit` | 50 | 最大件数（最大 200） |
| `wait_for_ready_ms` | 2500 | 第2層の読み込みを待つ時間（最大 30000） |

```text
[NOTE:SCRIPTS checked=120 in_assets=90 in_code=27 unused=2 check=1]
[UNUSED] Assets/Scripts/OldEnemy.cs:5 | T:Game.OldEnemy#a1b2c3
[UNUSED] Assets/Scripts/Test/Dummy.cs:3 | T:Dummy#0c9f11
[CHECK] Assets/Scripts/Boss.cs:3 | T:Game.Boss#d4e5f6 | the name is in a string: Assets/Scripts/Loader.cs:20
```

- 調べるのは、`MonoBehaviour` と `ScriptableObject` の派生クラスだけです。普通のクラスと、`EditorWindow` などのエディター拡張は調べません
- `path` は、調べるクラスの範囲です。使っている場所は、いつもプロジェクト全体から探します
- `path` が `Packages/` の下のときは、`Library/PackageCache/` のコードとアセットからも探します。パッケージは、ほかのパッケージのスクリプトを使えるためです
- `[UNUSED]` は、使っている場所が見つからなかったクラスです
- `[CHECK]` は、名前か属性で使われているかもしれないクラスです。行の最後の場所を確かめてください

| `[CHECK]` の理由 | 意味 |
| :--- | :--- |
| `the name is in a string` | 文字列の中に、クラスの名前があります |
| `the name is in an inactive #if branch` | 無効な `#if` の中に、クラスの名前があります |
| `the name could not be resolved` | クラスの名前があります。参照が足りないなどの理由で、何を指すか決められません |
| `the name is in a file outside the loaded projects` | csproj にない .cs の中に、クラスの名前があります。csproj が古いときなどです |
| `assets were not checked, its .meta file cannot be read` | `.meta` がないので、アセットの中を探せません |
| `code may find it by its attribute` | クラスか static のメンバーに、`System`、`UnityEngine`、`UnityEditor` 以外の名前空間の属性が付いています。または、`Preserve` が付いています。属性でクラスを探す仕組みがあるためです |

次のものは、使われているとみなします。

- クラスの宣言の外に、クラスの名前の参照がある（継承、`AddComponent<T>()`、テストからの参照も含む）
- アセットが使っている。そのプレハブが、どこからも使われていなくても同じです
- Unity が起動時などに呼ぶ属性がある（`RuntimeInitializeOnLoadMethod`、`InitializeOnLoad`、`MenuItem` など）

次のことは分かりません。クラスを消す前に確かめてください。

- 基底クラスやインターフェースから、リフレクションで探す使い方（`IsSubclassOf(typeof(Ability))` など）
- アセットの中のデータに、クラスの名前だけで書いた参照（ビジュアルスクリプティングなど）
- ほかのアセンブリのソースジェネレーターが作ったコードからの参照
- ほかのプロジェクトからの参照（パッケージを公開しているとき）
- プロジェクトのフォルダの外にあるパッケージの、アセットからの参照（`manifest.json` の `file:` で足したもの）
- `[UNUSED]` のクラスだけが使っているクラスは、答えに出ません。`[UNUSED]` のクラスを消したあとに、もう一度呼んでください

近似はしません。ワーカーがない、読み込み中、30 秒以内に答えないなどのときは、理由を付けてエラーにします。

## 見出し行の一覧

| 見出し | 意味 |
| :--- | :--- |
| `[WARN:NO_CSPROJ]` | `.csproj` を 1 つも読めませんでした。最初に成功した応答に、1 回だけ付きます。[Unity の注意](unity.md#csproj-とプリプロセッサシンボル) を見てください |
| `[WARN:CSPROJ]` | 一部の `.csproj` の読み込みに失敗しました |
| `[WARN:SYNTAX_ERRORS]` | ファイルに構文エラーがあります（一覧が欠けることがあります） |
| `[WARN:PREPROCESSOR_UNBALANCED]` | `#if` / `#endif` の対応が取れていません |
| `[WARN:ENCODING]` | UTF-16 のファイルか、UTF-8 でないファイルです |
| `[WARN:READ_FAILED]` | ファイルを読めませんでした |
| `[WARN:ANCHOR_STALE]` / `[WARN:ANCHOR_AMBIGUOUS]` / `[WARN:ANCHOR_NOT_FOUND]` | アンカーが古い / 複数に一致する / 見つからない |
| `[NOTE:ROOT]` | 起動したフォルダの下にある Unity プロジェクトを、ルートに選びました(`root`)。最初に成功した応答に、1 回だけ付きます |
| `[NOTE:COMMIT]` | `rev` で指定したコミット(`sha`)の内容で答えました |
| `[NOTE:PREPROCESSOR]` | 無効な `#if` 分岐があります。その中のシンボルは一覧に出ません |
| `[NOTE:ASSET_MATCHES]` | `find_references` で、シンボルを使うアセットがあります。`count` はアセットの数です。`limit` で切れた行も数えます |
| `[NOTE:ASSETS_NOT_READ]` | テキスト形式でないアセットを読んでいません。`count` は数、`paths` は 3 つまでです。そのアセットが使うスクリプトは分かりません |
| `[WARN:ASSETS_UNREADABLE]` | 読めなかったものがあります。開けないアセット、`.cs.meta` がないスクリプト、リンクのフォルダとファイルです。`count` は数、`paths` は 3 つまでです。そこで使うスクリプトは分かりません |
| `[NOTE:SCRIPTS]` | `find_unused_scripts` の件数です。`checked` は調べたクラス、`in_assets` はアセットが使うクラスの数です。`in_code` は、コードだけが使うクラスの数です |
| `[NOTE:INACTIVE_MATCHES]` | `find_references` で、無効な `#if` の中に、名前が同じ行があります。`count` は行の数、`files` はファイルの数です。`limit` で切れた行も数えます |
| `[NOTE:INACTIVE_NOT_SEARCHED]` | `find_references` で、無効な `#if` の中を探していません。インデクサと演算子には、探す名前がないためです。ワーカーが本体より古いときも付きます |
| `[NOTE:NO_MATCHES]` | 何も見つかりませんでした |
| `[NOTE:NO_FILES_MATCHED]` | `path_glob` に一致するファイルがありませんでした |
| `[NOTE:NO_ERRORS]` | `get_diagnostics` で、エラーが 0 件でした。`files` は、調べたファイルの数です |
| `[NOTE:TRUNCATED]` | `get_diagnostics` で、エラーの件数(`total`)が上限を超えました |
| `[NOTE:PROJECT_GUESSED]` | Unity: csproj に載っていないファイルを、推測したプロジェクト(`project`)で調べました。推測が外れると、実際にはないエラーが出ます |
| `[WARN:NOT_CHECKED]` | どのプロジェクトにも入っていない .cs を調べていません。`paths` は 3 つまでです |
| `[WARN:ANALYZER_FAILED]` | アナライザーかソースジェネレーターを読み込めないか、例外で止まりました。エラーが欠けることや、実際にはないエラーが出ることがあります |
| `[WARN:PROJECT_ERRORS]` | 対象のプロジェクトに、`path` で指定できない場所のエラーがあります。場所のないエラー、生成されたコードの中のエラー、読めない追加ファイルです。`(from a source generator)` は、ソースジェネレーターが出したものです。参照先を DLL で探すソースジェネレーター（Netcode for Entities など）は、ビルドが通るプロジェクトでもエラーを出します |
| `[NOTE:NO_FILES]` | フォルダに .cs がありません |
| `[NOTE:FILES_NOT_READ]` | 上限に達したので、残りのファイルは読んでいません |
| `[NOTE:FILES_SKIPPED]` | 大きすぎるファイルを読みませんでした |
| `[WARN:DEGRADED]` | 第2層の読み込みが不完全です。参照 DLL が欠けているときなどです |
| `[NOTE:UNITY_IMPLICIT_REF]` | Unity がコードを通さず使うシンボルです。メッセージメソッドと、Unity がシリアライズするフィールドです |
| `[STATUS:LOADING_FALLBACK]` | 第2層が使えないので、第1層の識別子の一致で近似しました |
| `[WARN:SYMBOLS_GUESSED]` | .NET: `#if` を、csproj から推測したシンボル(最初のターゲット、`DefineConstants`、`DEBUG`、`TRACE`)で評価しました。`Directory.Build.props` や条件は読まないので、外れることがあります。`#if` のあるファイルを含む応答(`get_outline`、`get_symbol_body`、`search_symbols`)のたびに付きます |
| `[WARN:SOLUTION_CHOSEN]` | .NET: ルートにソリューションが複数あるので、名前順で最初のものを使いました(`others` に残り)。`--solution` で選べます。`find_references` には毎回付きます。ほかの応答には、最初の 1 回だけ付きます |
| `[NOTE:NO_SOLUTION]` | .NET: ルートに `.sln` / `.slnx` がないので、ルートの下の全 `.csproj` を使いました(`csproj` に数)。付き方は `SOLUTION_CHOSEN` と同じです |
| `[NOTE:FIRST_TARGET]` | .NET: ターゲットが複数のプロジェクトでは、ファイルの `#if` を最初のターゲット(`target`)のシンボルで評価しました。順番は、csproj に書いた順です。ほかのターゲットでは違うことがあります |
| `[NOTE:NOT_IN_PROJECT]` | .NET: 読み込んだどのプロジェクトにも入っていないファイル(`path`)の `#if` を、シンボルなしで評価しました |
| `[NOTE:RELOADING]` | .NET: 読み直しの最中なので、`find_references` が前の中身で答えました。ファイルの変更は反映しています。`get_type_info` と `get_diagnostics` も同じです |
| `[NOTE:NOT_SEARCHED]` | .NET: `find_references` は、ソースジェネレーターの出力や XAML / Razor からの参照を返しません。プロジェクトにあるもの(`kinds`: `generators`、`xaml`、`razor`、`cshtml`)を知らせます |
| `[WARN:OUTSIDE_ROOT]` | .NET: `find_references` で、ルートの外のファイルの参照(`count` 件)を出していません |
| `[NOTE:GENERATED_EXCLUDED]` | .NET: `find_references` で、`obj/` の下の生成ファイルの参照(`count` 件)を出していません |

.NET の `find_references` では、表示したファイルに無効な `#if` の分岐があると、`[NOTE:PREPROCESSOR inactive_branches=N files=M]` が付きます。読み込む構成は Debug だけなので、その分岐の中の参照は返りません。名前が同じ行は、`[INACTIVE]` として返します。
