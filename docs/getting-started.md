# インストールと登録

## 必要なもの

- macOS または Windows
- Rust 1.88 以降（[rustup](https://rustup.rs) で入れられます）
- MCP クライアント。このドキュメントでは Claude Code を例にします
- `find_references` を正確な結果で使うときは、.NET 10 SDK（[ワーカーを入れる](#ワーカーを入れるfind_references-を使うとき)）

ビルド済みのバイナリはまだ配布していません。ソースからビルドします。

## インストール

Claude Code では、プラグインの `setup` スキルがこのページのインストール、登録、ワーカーのビルドを行います。入れ方は [README](../README.md#はじめかた) にあります。手で入れるときは、次に進んでください。

```sh
cargo install --locked --git https://github.com/chinpanGX/csharp-agent-tools csharp-agent-tools
```

`~/.cargo/bin`（Windows では `%USERPROFILE%\.cargo\bin`）に `csharp-agent-tools` が入ります。rustup で Rust を入れていれば、このフォルダは PATH に入っています。

```sh
csharp-agent-tools --version
```

更新するときは、同じコマンドに `--force` を付けて実行します。

### リポジトリからビルドする場合

```sh
git clone https://github.com/chinpanGX/csharp-agent-tools
cd csharp-agent-tools
cargo build --release
# できあがり: target/release/csharp-agent-tools（Windows では csharp-agent-tools.exe）
```

## Claude Code に登録する

Unity プロジェクトのフォルダか、.NET のプロジェクトのフォルダで実行します。Unity プロジェクトのフォルダは、`Assets/` と `ProjectSettings/` があるフォルダです。.NET のプロジェクトは、[.NET のプロジェクトで使うとき](#net-のプロジェクトで使うとき) を見てください。

```sh
cd /path/to/YourProject
claude mcp add csharp-agent-tools -- csharp-agent-tools
```

`--` より後ろが、サーバーを起動するコマンドです。`--root` を省くと、Claude Code を起動したフォルダが対象になります。別のフォルダを対象にするときは `--root` を付けます。

起動したフォルダが Unity プロジェクトでないときは、下のフォルダを 3 階層まで探します。Unity プロジェクトが 1 つだけ見つかれば、それを対象にします。
このとき、最初の答えに `[NOTE:ROOT]` が付きます。パスは、選んだプロジェクトからの相対になります。
次のときは選びません。対象は、起動したフォルダのままです。

- 複数見つかった。候補は警告に出ます
- 起動したフォルダの直下に、ソリューションか csproj がある
- `--root` か `--solution` を付けた。起動したフォルダを必ず対象にするときは、`--root .` を付けてください

```sh
claude mcp add csharp-agent-tools -- csharp-agent-tools --root /path/to/YourProject
```

チームで共有したいときは `--scope project` を付けます。Claude Code は、登録をプロジェクト直下の `.mcp.json` に書きます。

```sh
claude mcp add --scope project csharp-agent-tools -- csharp-agent-tools
```

`.mcp.json` を直接書く場合は次のとおりです。

```json
{
  "mcpServers": {
    "csharp-agent-tools": {
      "command": "csharp-agent-tools",
      "args": []
    }
  }
}
```

登録できたかは `claude mcp list` で確かめられます。Claude Code の中では `/mcp` で状態を見られます。起動中の Claude Code には、新しい登録が反映されません。登録したあとに起動し直してください。

### 他の MCP クライアント

標準入出力（stdio）で動く普通の MCP サーバーです。クライアントの設定に、コマンド `csharp-agent-tools` と必要な引数（`--root` など）を書いてください。

## ワーカーを入れる（find_references を使うとき）

`find_references` には、C#（Roslyn）のワーカー `csharp-agent-tools-worker` が答えます。ワーカーは `cargo install` では入りません。
ワーカーがないと、`find_references` は識別子の一致による近似を返します。そのとき `[STATUS:LOADING_FALLBACK]` を付けます。`get_type_info`、`get_diagnostics`、`find_unused_scripts` は、ワーカーがないとエラーになります。ほかのツールは、ワーカーなしで使えます。

ワーカーのビルドには .NET 10 SDK が要ります。実行には .NET 10 のランタイムが要ります。ランタイムは SDK に入っています（[ダウンロード](https://dotnet.microsoft.com/download)）。

```sh
git clone https://github.com/chinpanGX/csharp-agent-tools
cd csharp-agent-tools
dotnet publish worker/CSharpAgentTools.Worker -c Release -o target/worker
# できあがり: target/worker/csharp-agent-tools-worker（Windows では csharp-agent-tools-worker.exe）
```

`target/worker` には、実行ファイルのほかに DLL ができます。実行ファイルだけを別の場所に移すと動きません。移すときはフォルダごと移してください。

登録のときに、`--worker` で実行ファイルを指定します（`.dll` は指定できません）。パスは絶対パスで書いてください。相対パスは `--root` からではなく、サーバーを起動したときのカレントフォルダから数えるためです。
すでに登録してあるときは、まず `claude mcp remove csharp-agent-tools` で消します。そのあとで登録し直します。
古い名前の `csharp-mcp` で登録してあるときは、`claude mcp remove csharp-mcp` で消します。環境変数 `CSHARP_MCP_WORKER` は、`CSHARP_AGENT_TOOLS_WORKER` に変えてください。

```sh
cd /path/to/YourProject
# macOS
claude mcp add csharp-agent-tools -- csharp-agent-tools --worker /path/to/csharp-agent-tools/target/worker/csharp-agent-tools-worker
# Windows
claude mcp add csharp-agent-tools -- csharp-agent-tools --worker C:/path/to/csharp-agent-tools/target/worker/csharp-agent-tools-worker.exe
```

`--scope project` で `.mcp.json` を共有するときは、`--worker` を書かないでください。人によってパスが違うためです。代わりに、各自が環境変数 `CSHARP_AGENT_TOOLS_WORKER` に実行ファイルのパスを入れてください。

サーバーは、ワーカーを次の順に探します。

1. `--worker <PATH>` オプション
2. 環境変数 `CSHARP_AGENT_TOOLS_WORKER`
3. `csharp-agent-tools` 本体と同じフォルダの `csharp-agent-tools-worker`（Windows では `csharp-agent-tools-worker.exe`）

Unity のプロジェクトでは、ワーカーは Unity が作った `.csproj` を読みます(.NET のプロジェクトは[下](#net-のプロジェクトで使うとき))。`.csproj` がないときは、Unity で次のメニューを実行してください。**Preferences > External Tools > Regenerate project files** です。

動いているかは、`find_references` の答えで確かめられます。答えの先頭に並ぶ `[...]` の行に `[STATUS:LOADING_FALLBACK]` がなければ、ワーカーが答えています。
起動した直後は読み込み中なので、読み込みが終わるまでは近似になります。`[STATUS:LOADING_FALLBACK]` が付いたままのときは、[トラブルシューティング](unity.md#find_references-に-statusloading_fallback-が付く) を見てください。

ワーカーを更新するときは、まず MCP サーバー（Claude Code）を終了します。次に、`git pull` と、上と同じ `dotnet publish` を実行します。最後に、MCP サーバーを起動し直します。

## .NET のプロジェクトで使うとき

ルートに `Assets/` と `ProjectSettings/ProjectVersion.txt` がなければ、.NET のプロジェクトとして読みます。対象は、SDK 形式の `.csproj` と、`.sln` / `.slnx` / `.slnf` です。
読むものは、次の順で決めます。`--solution` で指定したものがあれば、それを読みます。なければ、ルート直下のソリューションを読みます(複数あれば名前順で最初)。それもなければ、ルートの下の全 `.csproj` を読みます。

> **リポジトリのコードが動きます。** ワーカーは、プロジェクトを開くときに MSBuild の design-time build を行います。これは IDE と同じです。ここでの IDE は、Visual Studio、Rider、VS Code の C# 拡張です。
> `.csproj`、`Directory.Build.props`、`.targets` などに書いてある MSBuild のコード(`Exec` などのタスク)が、あなたの権限で動きます。
> プロジェクトのアナライザーとソースジェネレーターの DLL も動きます。アナライザーが動くのは、`get_diagnostics` を呼んだときです。
> 信頼していないリポジトリでは、`--no-semantic` を付けて起動してください。そのときは第1層だけで動きます。`find_references` は近似になります。
> `claude mcp add --scope user` で登録すると、Claude Code を開いたどのフォルダでもこれが起きます。信頼していないリポジトリを開くことがあるなら、プロジェクトごとに登録してください。
> 起動するたびに、標準エラーにも同じ注意を 1 行出します。MCP クライアントは、ふつうこれを表示しません。

- ワーカーを動かす PC に、プロジェクトをビルドできる .NET SDK が要ります(`global.json` があれば、その版)
- 先に `dotnet restore` を済ませてください。restore していないプロジェクトがあると、参照の解決が欠けます。そのときは `degraded` になります。ログにそのことが出ます。
  ワーカーは restore をしません。ただし、`Sdk="Name/1.0"` のような NuGet の SDK は別です。design-time build のときに、NuGet から取ってきます(IDE と同じ)
- design-time build は `obj/` にファイル(`GlobalUsings.g.cs` など)を書きます。IDE のビルドと同時に動くと、両方が同じファイルに書くことがあります
- `.csproj`、`*.props`、`*.targets`、ソリューション、`global.json`、`NuGet.config`、`packages.lock.json`、`project.assets.json` が変わると、裏で読み直します。
  読み直しの間も、`find_references` は前の中身で答えます。ただし、ファイルの変更は反映しています。このとき `[NOTE:RELOADING]` を付けます
- SDK がないと、読み込みに失敗します。そのあとで SDK を入れたときは、MCP サーバー(Claude Code)を起動し直してください
- ワーカーは design-time build のために別のプロセス(BuildHost)を起動します。BuildHost は、ふつうは読み込みが終わると自分で終わります。
  リポジトリの target が止まって、読み込みが終わらないことがあります。そのときも、MCP サーバーを終了すると BuildHost とその子は止まります。
  ただし macOS でワーカーだけが強制終了されたときは、target が終わるまで残ることがあります。読み直しで前の読み込みを取り消したときは、target が終わるか MCP サーバーが終わるまで残ります
- 複数ターゲット(`TargetFrameworks`)のプロジェクトは、ターゲットごとに読みます。`find_references` は全ターゲットの結果をまとめます。
  `#if` の注記と第1層の評価には、最初のターゲット(csproj に書いた順)のシンボルを使います(`[NOTE:FIRST_TARGET]`)
- ワーカーの読み込みが終わるまでは、`#if` のシンボルを csproj から推測します(`[WARN:SYMBOLS_GUESSED]`)。`Directory.Build.props` や条件は読まないので、外れることがあります
- `find_references` は、次のものを返しません。ソースジェネレーターの出力と、XAML / Razor / `.cshtml` からの参照です(プロジェクトにあれば `[NOTE:NOT_SEARCHED]`)。
  ルートの外のファイル(`[WARN:OUTSIDE_ROOT]`)と、`obj/` の下の生成ファイル(`[NOTE:GENERATED_EXCLUDED]`)も返しません。見出し行は[ツールリファレンス](tools.md#見出し行の一覧)にあります

## コマンドラインオプション

| オプション | 内容 |
| :--- | :--- |
| `--root <DIR>` | 対象の Unity プロジェクト、または .NET のプロジェクトのフォルダ（既定: 現在のフォルダ。下に 1 つだけある Unity プロジェクトを選ぶこともあります） |
| `--solution <PATH>` | Unity: プリプロセッサシンボルを読む `.csproj` です（ルートからの相対パス）。`.sln` を指定すると、その `.sln` と同じフォルダの `.csproj` をすべて読みます（`.sln` の中身は読みません）。省くと、ルート直下の `.csproj` をすべて読みます。1 つもなければ、3 階層下まで探します。.NET: 読み込む `.csproj` / `.sln` / `.slnx` / `.slnf` です |
| `--read-only` | 書き込みをすべて拒否します。`edit_symbol` はツールの一覧に出ません |
| `--allow-write <DIR>` | 既定のほかにも書き込みを許可します。既定は、Unity では `Assets/`、.NET ではルート全体です。複数回指定できます（例: `--allow-write Packages/com.example.mypackage`） |
| `--allow-root <DIR>` | このフォルダの下にある別のプロジェクトを、ツールの `root` 引数で読めるようにします。読み取りだけです。複数回指定できます。相対パスは、サーバーを起動したフォルダから数えます |
| `--no-semantic` | C# ワーカーを起動しません（`find_references` は近似になります）。.NET のプロジェクトで、リポジトリの MSBuild のコードを動かしたくないときにも使います |
| `--worker <PATH>` | `find_references` に使う C# ワーカーの実行ファイルです。既定は、環境変数 `CSHARP_AGENT_TOOLS_WORKER` です。なければ、`csharp-agent-tools` と同じフォルダの `csharp-agent-tools-worker` です |
| `-h`, `--help` | ヘルプ |
| `-V`, `--version` | バージョン |

ログは標準エラーに出ます。標準出力は MCP の通信専用です。

## 別のフォルダのプロジェクトも読む

設計書のリポジトリから、コードのリポジトリを読むときなどに使います。`--allow-root` で、読んでよいフォルダを決めます。

```sh
claude mcp add csharp-agent-tools -- csharp-agent-tools --allow-root /path/to/repos
```

ツールの `root` 引数に、そのフォルダか、下のプロジェクトのフォルダを渡します。あとから作ったフォルダも、起動し直さずに読めます。
使えるツールと制約は、[ツールリファレンス](tools.md#別のプロジェクトを読むroot)を見てください。

## 1 回だけ実行する

MCP を通さずに、ツールを 1 回だけ実行できます。スクリプトやフックから使えます。

```sh
csharp-agent-tools outline Assets/Scripts/Player --root /path/to/YourProject
csharp-agent-tools symbol-body Assets/Scripts/Player.cs Move --root /path/to/YourProject
csharp-agent-tools search-symbols Player --kind type --root /path/to/YourProject
csharp-agent-tools search-pattern '\.Sort\(' --path-glob 'Assets/**' --root /path/to/YourProject
```

- 答えは、同じ引数の MCP のツールの、最初の答えと同じです。標準出力に出します
- エラーは標準エラー出力に出します
- 終了コードは、成功なら 0、失敗なら 2 です。何も見つからないときも 0 です
- C# のワーカーは使いません。.NET のプロジェクトでは、`#if` のシンボルを csproj から推測します
- `--rev <コミット>` を付けると、git のコミットの内容で答えます
- `-` で始まる文字列を検索するときは、前に `--` を置きます。オプションは `--` より前に書きます
- 使える引数は `csharp-agent-tools --help` で確かめてください

## 使い方の流れ

サーバーは、エージェントに次の順で使うよう案内します。この案内は、サーバーがクライアントに渡す説明に書いてあります。

1. `search_symbols` で型やメンバーを名前で探します。文字列やコメントは `search_pattern` で探します
2. `get_outline` でファイルやフォルダの型・メンバーとアンカーを一覧します
3. `get_symbol_body` で必要なメンバーの本文だけを読みます
4. `edit_symbol` でアンカーとハッシュを指定して書き換えます
5. `find_references` でシンボルの呼び出し元、書き込み、実装を探します（ワーカーが要ります）

各ツールの引数と出力は [ツールリファレンス](tools.md) を見てください。
