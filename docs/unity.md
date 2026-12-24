# Unity で使うときの注意とトラブルシューティング

## csproj とプリプロセッサシンボル

`#if UNITY_EDITOR` などを正しく判定するため、起動時にプロジェクト直下の `.csproj` を読みます。この `.csproj` は、Unity が作るものです。直下になければ、3 階層下まで探します。`.csproj` からは、`<DefineConstants>` と `<Compile Include>` を読みます。ファイルごとに、そのファイルが入っているプロジェクトのシンボルを使います。どの `.csproj` にも載っていない新しいファイルには、`Assembly-CSharp` のシンボルを使います。`Assembly-CSharp` がなければ、最初に見つかった `.csproj` のシンボルを使います。

`.csproj` は Git で管理しないことが多いので、クローンした直後はありません。そのときは `[WARN:NO_CSPROJ]` を出します。代わりに、`ProjectSettings/ProjectVersion.txt` のバージョンから推定したシンボルを使います。推定するのは、`UNITY_EDITOR`、`DEBUG`、`TRACE` と、`UNITY_2022_3_OR_NEWER` のようなバージョンシンボルです。プラットフォームのシンボル（`UNITY_IOS` など）や Scripting Define Symbols は推定できません。

正確なシンボルを使うには、まず Unity で `.csproj` を作ります。作るには、次のメニューを実行します。**Preferences > External Tools > Regenerate project files** です。そのあと、MCP サーバーを起動し直してください（`.csproj` は起動時にだけ読みます）。

無効な分岐は、定義のないシンボルの `#if` です。無効な分岐の中のコードは、一覧にも検索にも出ません。`[NOTE:PREPROCESSOR inactive_branches=N]` が付いているときは、無効な分岐があります。文字列で探したいときは `search_pattern` を使ってください（こちらは無効な分岐も探します）。`find_references` は、無効な分岐の中で名前が同じ行を `[INACTIVE]` として返します。

## アセットの参照

[`find_references`](tools.md#unity-のアセットの参照) と [`find_unused_scripts`](tools.md#find_unused_scripts) は、プレハブやシーンなどのアセットを読みます。

- 読めるのは、テキスト形式のアセットだけです。形式は **Project Settings > Editor > Asset Serialization** で決まります。`Force Text` にしてください
- テキスト形式でないアセットがあると、`[NOTE:ASSETS_NOT_READ]` が付きます。`Force Text` でも、Unity がバイナリで書くアセットがあります（地形のデータなど）
- 最初に呼んだときに、すべてのアセットを読みます。2 回目からは、変わったファイルだけを読みます
- スクリプトの `.meta` がないと、アセットの参照は見つかりません。そのときは `[WARN:ASSETS_UNREADABLE]` か `[CHECK]` で知らせます。`.meta` は Unity が作ります
- シンボリックリンクとジャンクションの中のアセットは読みません。これも `[WARN:ASSETS_UNREADABLE]` で知らせます

## 書き込める範囲

- 既定で書き込めるのは `Assets/` の下だけです
- 埋め込みパッケージ（`Packages/com.example.mypackage` など）を編集するときは、`--allow-write Packages/com.example.mypackage` を付けて起動します
- `Library/`、`Temp/`、`Logs/`、`obj/`、`UserSettings/`、`.git/`、`.vs/`、`.idea/` には、`--allow-write` を付けても書き込めません
- `Library/PackageCache/` のパッケージは検索・閲覧だけできます
- `edit_symbol` は、既存のファイルを書き換えるだけです。新しいファイルや `.meta` は作りません

## Unity エディターと一緒に使う

- `edit_symbol` で書き換えると、Unity は通常の保存と同じようにファイルの変更を検知します。そのあと再コンパイルします
- MCP サーバーは、検索のたびに更新日時とサイズを見ます。そのため、Unity や IDE で直した内容も、次の検索から反映します
- 第2層（`find_references`）を使うときは、ファイルを監視します。変更はワーカーに送ります。Unity が csproj を作り直したときは、ワーカーが読み直します。asmdef を足したときなどに、Unity は csproj を作り直します。読み直しの間に届いた `find_references` には、読み直しが終わるのを待ってから答えます。30 秒を超えると近似になります
- 監視するのは `Assets/`、`Packages/` とルート直下だけです。シンボリックリンクやジャンクションで `Assets/` に入れたフォルダは、中の変更が届きません。そのフォルダの中を `edit_symbol` 以外で直したあとは、MCP サーバーを起動し直してください
- Perforce などで読み取り専用になっているファイルは、チェックアウトするまで書き換えられません

## トラブルシューティング

### Claude Code にツールが出てこない

- `claude mcp list` で `csharp-agent-tools` が `Connected` になっているか確かめてください
- `csharp-agent-tools --version` がターミナルで動くか確かめてください。動かなければ、`~/.cargo/bin`（Windows では `%USERPROFILE%\.cargo\bin`）が PATH に入っていません。登録のときにフルパスを書いても構いません

```sh
claude mcp add csharp-agent-tools -- /Users/you/.cargo/bin/csharp-agent-tools
```

### シンボルが見つからない

- `#if` の中なら、上の「csproj とプリプロセッサシンボル」を見てください
- `path_glob` を付けているなら、`[NOTE:NO_FILES_MATCHED]` が出ていないか見てください
- `Samples~` のような `~` で終わるフォルダや、`Library/PackageCache/` 以外の `Library/` は検索しません
- UTF-16 のファイルは解析しません（`[WARN:ENCODING]` が出ます）。UTF-8 で保存し直してください

### 最初の検索が遅い

起動直後は、裏ですべての .cs を解析しています。ファイル数が多いと数秒かかることがあります。かかった時間は起動ログに出ます。2 回目以降は、変わったファイルだけを解析し直します。

### find_references に [STATUS:LOADING_FALLBACK] が付く

第2層（C# のワーカー）が答えられません。そのため、識別子の一致で近似しています。`reason` に理由が入ります。

| `reason` | 対処 |
| :--- | :--- |
| `no C# worker is running` | ワーカーが見つからないか、起動できませんでした。`--no-semantic` を付けて起動したときも、こうなります。[ワーカーを入れる](getting-started.md#ワーカーを入れるfind_references-を使うとき) の手順で入れます。また、`--worker` のパスが実行ファイル（`.dll` ではない）を指しているか確かめます |
| `C# worker exited: ...` | ワーカーが途中で終了しました。`--worker` に `.dll` を指定していないか確かめます。.NET 10 のランタイムが入っているかも確かめます（`dotnet --list-runtimes`）。そのあと、MCP サーバーを起動し直します |
| `semantic layer is still loading` | 読み込み中です。待ってから呼び直します。または、`wait_for_ready_ms` を大きくします（最大 30000） |
| `semantic layer failed to load: no .csproj found ...` | Unity で次のメニューを実行します。**Preferences > External Tools > Regenerate project files** です。そのあと、MCP サーバーを起動し直します |
| `semantic layer failed to load: ...`（上以外） | ログに出ているワーカーのエラーを確かめます。そのあと、MCP サーバーを起動し直します |
| `semantic layer cannot answer: ...` | そのファイルが、ワーカーの読み込んだプロジェクトにありません。Unity が csproj に入れないパッケージなどです。または、その位置にシンボルが見つかりません。近似の結果を使ってください |
| `C# worker did not answer in time` | ワーカーが 30 秒以内に答えませんでした。呼び直しても同じなら、近似の結果を使ってください |

ワーカーの状態は、ログの `worker state:` の行でも分かります（`Loading`、`Ready`、`Degraded`、`Failed`、`Exited`）。ワーカーが見つからないときは、`no C# worker found; semantic tools are disabled` と出ます。`--worker` などで指定したパスから起動できないときは、`cannot start worker <パス>: ...; semantic tools are disabled` と出ます。

### edit_symbol が拒否される

エラーメッセージに理由が書いてあります。

| メッセージ | 対処 |
| :--- | :--- |
| `conflict: ...` | 宣言かファイルが変わっています。`get_symbol_body` か `get_outline` で読み直します。そのあと、新しいハッシュで再実行します |
| `new_code has a syntax error ...` | `new_code` を直します。何行目かが書いてあります |
| `the edit would introduce a syntax error ...` | 置き換えた後のファイルに構文エラーが出ます。`new_code` が置き換える範囲に合っているかを確かめます。たとえば、`replace_body` に宣言ごと渡していないかを確かめます |
| `... contains #if/#endif lines ...` | 宣言の中に `#if` があるので `replace_member` は使えません。`replace_body`、または `delete_member` と `insert_*` を使います |
| `... is declared together with ...` | `int a, b;` のような宣言です。手で分けてから編集します |
| `... is ambiguous` / `... not found ...` | アンカーを `get_outline` で取り直します |
| `... unbalanced #if/#endif ...` | `#if` と `#endif` の対応を確かめます |
| `... is read-only ...` | ファイルをチェックアウトするか、読み取り専用を外します |
| `path is not in a writable area` | `--allow-write` で書き込みを許可します |
| `edit_symbol` がツールの一覧にない | `--read-only` を外して起動し直します |
| `refusing to write through a symbolic link` | リンク先の実体のファイルを指定します（ルートの中にある場合） |
| `edit_symbol only edits .cs files` | .cs 以外は編集できません |
| `... is not valid UTF-8 ...` | UTF-8 で保存し直します |

### ログを見たい

ログは標準エラーに出ます。起動時に、ルート、Unity プロジェクトかどうか、読んだ `.csproj` の数、キャッシュを作るのにかかった時間が出ます。
