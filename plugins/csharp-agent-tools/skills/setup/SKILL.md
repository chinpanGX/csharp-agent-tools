---
name: setup
description: Use when the user wants to install, register, update or repair the csharp-agent-tools MCP server for a Unity or .NET project, or when find_references keeps returning [STATUS:LOADING_FALLBACK].
disable-model-invocation: true
---

# csharp-agent-tools のセットアップ

本体(Rust)とワーカー(C#)を同じコミットからビルドし、今のプロジェクトに登録する。更新のときも同じ手順を使う。
コマンドは自分で実行する。
利用者に頼むのは、下で「尋ねる」「頼む」と書いた所だけにする。

置き場所は次に固定する。`<HOME>` はホームの絶対パスに置き換える(Windows では `C:/Users/you` の形)。

| もの | 場所 |
| :--- | :--- |
| ソース | `<HOME>/.csharp-agent-tools/src` |
| ワーカー | `<HOME>/.csharp-agent-tools/worker/csharp-agent-tools-worker`(Windows では末尾に `.exe`) |
| 本体 | `<HOME>/.cargo/bin/csharp-agent-tools`(Windows では末尾に `.exe`)。`cargo install` が別の場所を出力したら、その場所 |

## 1. 調べる

版はホームで調べる。対象のリポジトリの `rust-toolchain.toml` や `global.json` を拾わないためである。登録は対象のプロジェクトのルートで調べる。

```sh
cd "<HOME>" && rustc --version      # 1.88 以降が要る
cd "<HOME>" && dotnet --list-sdks   # 10.0 の SDK が要る(ワーカーを使うとき)
cd "<プロジェクト>" && claude mcp get csharp-agent-tools   # スコープ、コマンド、引数、環境変数を控える
cd "<プロジェクト>" && claude mcp get csharp-mcp           # 古い名前の登録
```

- 対象のフォルダは、登録に `--root` があればその場所、なければプロジェクトのルートとする。
- 対象に `Assets/` と `ProjectSettings/ProjectVersion.txt` があれば Unity、なければ .NET のプロジェクトとする。
- 対象の下に `.sln` / `.slnx` / `.slnf` / `.csproj` も `Assets/` もなければ、対象のフォルダを尋ねる。
- `claude mcp get` は引数を引用符なしで出す。空白を含むパスは、登録し直すときに引用符で囲む。

## 2. 尋ねる

当てはまるものだけを、1 回にまとめて尋ねる。「全部任せる」と言われていても尋ねる。

- **いつも**: このリポジトリを信頼するか。ワーカーを使うと、リポジトリのコードが利用者の権限で動く。.NET では MSBuild の design-time build が動く。Unity では `.csproj` にあるソースジェネレーターの DLL が動く。同じ対象を `local` スコープに `--worker` 付きで登録してあれば尋ねない。
- **Unity で、今の登録に `--no-semantic` があるとき**: 外してワーカーを使ってよいか。
- **Rust がない、または古いとき**: rustup で入れて(更新して)よいか。
- **.NET 10 SDK がないとき**: https://dotnet.microsoft.com/download から入れてよいか。信頼しないリポジトリでは要らない。対象に `global.json` があれば、その版の SDK も要る。

はっきり「信頼する」と答えたとき以外は、信頼しないものとして扱う。信頼しない、または SDK を入れないときは、ワーカーなしで進める。手順 3 の `dotnet publish` を飛ばし、手順 4 で `--worker <パス>` の代わりに `--no-semantic` を付ける。`--no-semantic` なら、これらのコードは動かない。

## 3. ビルドする

先に、動いているサーバーを調べる。Windows では、動いている実行ファイルを上書きできない。

```sh
tasklist | grep -i csharp-agent-tools   # macOS では pgrep -fl csharp-agent-tools
```

動いていれば、止めるよう利用者に頼んで待つ。このセッションのものは `/mcp` で `csharp-agent-tools` を無効にする。ほかのセッションのものは、そのセッションを終了する。プロセスを強制終了しない。Unity でルートに `.csproj` がなければ、手順 5 の再生成も一緒に頼む。

ソースのフォルダがなければ clone し、あれば pull する。

```sh
git clone https://github.com/chinpanGX/csharp-agent-tools "<HOME>/.csharp-agent-tools/src"   # ないとき
git -C "<HOME>/.csharp-agent-tools/src" pull --ff-only                                       # あるとき
```

```sh
cd "<HOME>/.csharp-agent-tools/src" && cargo install --locked --force --path crates/csharp-agent-tools
cd "<HOME>/.csharp-agent-tools/src" && dotnet publish worker/CSharpAgentTools.Worker -c Release -o "<HOME>/.csharp-agent-tools/worker"
```

Rust を入れた直後は、`cargo` が PATH にないことがある。そのときは `<HOME>/.cargo/bin/cargo` を使う。
初回のビルドは数分かかることがある。Bash のタイムアウトを 600000 ms にする。失敗したら、登録を変えずにエラーを報告して止まる。信頼しないリポジトリなら、`/mcp` で無効にしたままにするよう伝える。

## 4. 登録する

ビルドがすべて成功してから、プロジェクトのルートに戻って行う。

**登録はいつも `local` スコープに行う。`user` と `project` の登録は変えない。** `user` を変えると、ほかのリポジトリでもワーカーが動いたり止まったりする。`project` の `.mcp.json` はチームで共有している。`local` は両方より優先される。

今効いている登録の本体、ワーカー、引数がすでに目的どおりなら、登録し直さない。違うときは、次を実行する。

```sh
claude mcp remove csharp-mcp -s local           # 古い名前の登録が local にあるときだけ
claude mcp remove csharp-agent-tools -s local   # 登録が local にあるときだけ
# macOS
claude mcp add csharp-agent-tools -s local -- "<HOME>/.cargo/bin/csharp-agent-tools" --worker "<HOME>/.csharp-agent-tools/worker/csharp-agent-tools-worker" <引き継ぐ引数>
# Windows
claude mcp add csharp-agent-tools -s local -- "<HOME>/.cargo/bin/csharp-agent-tools.exe" --worker "<HOME>/.csharp-agent-tools/worker/csharp-agent-tools-worker.exe" <引き継ぐ引数>
```

- 今効いている `csharp-agent-tools` の登録(別のスコープでもよい)から、`--root`、`--solution`、`--read-only`、`--allow-write` と環境変数を引き継ぐ。その登録がなければ `csharp-mcp` から引き継ぐ。環境変数は `--` の前に `-e KEY=値` で付ける。
- `CSHARP_MCP_WORKER`、`CSHARP_AGENT_TOOLS_WORKER`、前の `--worker`、`--no-semantic` は引き継がない。
- 対象のフォルダが Claude Code を起動したフォルダと違うときは、`--root "<対象の絶対パス>"` を付ける。
- `add` が失敗したら、控えた内容で前の登録に戻してから報告する。
- `csharp-mcp` が `user` か `project` にあるときは、消さずに報告する。信頼しないリポジトリなら、`/mcp` で `csharp-mcp` を無効にするよう頼む。

## 5. 確かめる

`Disabled for this project` と出たら、手順 3 で無効にしたためである。失敗ではない。Claude Code を再起動してから `/mcp` で有効に戻すよう、利用者に頼む。再起動の前に戻すと、古い登録で動くことがある。

```sh
claude mcp get csharp-agent-tools   # Connected と、登録した引数が出る(ワーカーの動作は分からない)
```

ワーカーを使うときは、読み込みに要るものもそろえる。

- Unity: ルートに `.csproj` がなければ、Unity で **Preferences > External Tools > Regenerate project files** を実行するよう頼む。
- .NET: 信頼すると答えたリポジトリなら `dotnet restore` を実行する。

最後に、次を報告する。

1. 本体の版(`csharp-agent-tools --version`)と、ソースのコミット
2. 登録の引数。残した `user` / `project` の登録。`--no-semantic` にしたなら、`find_references` が近似になることと、その理由
3. Claude Code の再起動が要ること。`/mcp` で無効にしていたら、再起動のあとで有効に戻すこと
4. ワーカーを使うときだけ: 再起動のあとに `find_references` を 1 回呼び、`[STATUS:LOADING_FALLBACK]` が付かなければワーカーが動いていること。それまでは「ワーカーの動作は未検証」と書く

`[STATUS:LOADING_FALLBACK]` が付いたままなら、`<HOME>/.csharp-agent-tools/src/docs/unity.md` の `reason` の表で原因を調べる。
