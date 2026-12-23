# Phase 2 の計画

Phase 2 では、第2層を作ります。第2層は、C# + Roslyn のワーカーです。これで、`find_references` を使えるようにします。
`get_diagnostics` は仕様どおり Phase 3 で作ります。

## 構成

```text
Claude Code ──MCP(stdio)── csharp-agent-tools（Rust）──JSON Lines(stdio)── csharp-agent-tools-worker（C#）
                              │ 第1層: tree-sitter            │ 第2層: AdhocWorkspace + Roslyn
                              │ ファイル監視（notify）         │
```

- MCP で通信するのは Rust だけです。ワーカーは Rust の子プロセスです。ワーカーの起動と停止は、Rust が行います。
- アンカー ID を扱うのも Rust だけです。Rust は、アンカーを「ファイルと行・列」に変えてワーカーに渡します。ワーカーは位置で答えます。
- ファイル監視は Rust 側に置きます。変わったファイルの一覧を、第1層のキャッシュとワーカーの両方に渡します。
  Rust の `notify` クレートは、Windows と macOS の両方で動きます。テストも、クラウドの手元で動かせます。
- ワーカーがない、起動できない、読み込みに失敗した場合は、第1層だけで動き続けます（仕様 3.2 の Fatal）。

## ワーカーとの通信

1 行に 1 つの JSON を、ワーカーの標準入出力でやり取りします。JSON は、JSON-RPC 2.0 の形です。
MCP を使わない理由は 2 つです。内部の通信には、初期化の手順やツール一覧が要りません。また、C# 側を `System.Text.Json` だけで書けます。
ワーカーは、ログを標準エラーに出します。Rust は、それを自分の標準エラーに書き出します。

```jsonc
// Rust → ワーカー（最初の要求: 読み込みを始める。応答はすぐ返し、読み込みは裏で進める）
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"root":"/path/to/UnityProject","clientVersion":"0.0.1"}}
{"jsonrpc":"2.0","id":1,"result":{"version":"0.0.1"}}
// Rust → ワーカー（要求）
{"jsonrpc":"2.0","id":2,"method":"findReferences","params":{"path":"Assets/A.cs","line":10,"column":17,"kind":"all"}}
// ワーカー → Rust（応答）
{"jsonrpc":"2.0","id":2,"result":{...}}
{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"..."}}
// ワーカー → Rust（通知: 読み込みの状態）
{"jsonrpc":"2.0","method":"status","params":{"state":"ready","projects":15,"documents":556,"unresolvedReferences":0,"warnings":[]}}
// Rust → ワーカー（通知: ファイルが変わった / 終了）
{"jsonrpc":"2.0","method":"filesChanged","params":{"paths":["Assets/A.cs"]}}
{"jsonrpc":"2.0","method":"reload"}   // csproj / asmdef が変わった、または監視が取りこぼした
{"jsonrpc":"2.0","method":"exit"}
```

- ワーカーの標準出力は UTF-8 です。1 行に 1 つの JSON だけを書きます。ログはすべて標準エラーに出します。
  .NET では、`Console.OutputEncoding` を UTF-8 にします。
- ワーカーは `exit` 通知を受けたとき、または標準入力が閉じたときに終了します。読み込み中も、標準入力を監視します。
  Rust は、終了するときに `exit` を送ります。続けて、標準入力を閉じます。2 秒待ってもワーカーが終わらなければ、強制終了します。
- 応答の来ない要求は、Rust 側で時間切れにします。時間切れのあとに届いた応答は捨てます。
- 行と列は 1 始まりです。列は UTF-16 のコード単位で数えます（Roslyn の `LinePosition` と同じ）。1 行目の BOM は数えません。
- パスはルートからの相対パスで、区切りは `/` です。
- 状態は `loading` → `ready`（または `degraded` / `failed`）です。`degraded` のとき、第2層のツールは `[WARN:DEGRADED ...]` を付けます。

## ワーカーの置き場所

次の順に探します。

1. `--worker <PATH>` オプション
2. 環境変数 `CSHARP_AGENT_TOOLS_WORKER`
3. `csharp-agent-tools` 本体と同じフォルダの `csharp-agent-tools-worker`（Windows では `.exe`）

相対パスは、`--root` ではなく、起動したときのカレントフォルダから数えます。
指定するのは実行ファイル（`dotnet publish` で作る apphost）です。`.dll` は指定できません。

ワーカーの配布方法（`dotnet tool` にするかなど）は、動くものができてから決めます。それまでは `dotnet publish` で作ったものを上のどれかで指定します。

## PR の分け方

| PR | 内容 | テスト |
| :--- | :--- | :--- |
| E | 計画と、通信の Rust 側（`worker.rs`）です。Rust 側の中身は、起動、要求と応答の対応付け、状態、時間切れ、異常終了です | Rust（手元）。偽のワーカーを使います |
| F | C# ワーカーです。csproj の XML を読んで、`AdhocWorkspace` を組み立てます。Phase 0 の検証ツールを元にします。状態の通知と `findReferences` も入れます | xUnit（CI のみ）。Unity なしで作れる偽の Unity 形式 csproj と `UnityEngine` のスタブ DLL を使います |
| G | `find_references` ツールです。中身は、アンカーから位置への変換、`kind`、`wait_for_ready_ms`、`[STATUS:LOADING_FALLBACK]`、`[NOTE:UNITY_IMPLICIT_REF]`、決まった並び順です | Rust（手元）+ CI で本物のワーカーとの E2E |
| H | ファイル監視です。Assets/ と Packages/ だけを再帰的に監視します。デバウンスは 300ms です。フォルダの削除と移動を扱います。取りこぼしたときと、csproj の再生成のときに読み直します。`edit_symbol` 直後の自分の書き込みの抑止も入れます | Rust（手元）+ C#（CI） |

Unity と実プロジェクトが要る確認は Windows 実機で行います。手順は [Phase 2 の実機確認](phase2-verification.md) にあります。

## 完了条件（仕様 7 の Phase 2）

1. 実 Unity プロジェクト（旧形式 csproj）を読み、`UnityEngine` の型を解決できること
2. DLL が欠けているとき `[WARN:DEGRADED]` が出ること
3. `Library/` に大量のファイルができても監視が止まらず、取りこぼしから戻れること
4. 読み込み前の `find_references` が `wait_for_ready_ms` だけ待ち、時間切れになったら近似の結果を返すこと
5. 10 並列の読み取りと連続編集で、デッドロックや例外が起きないこと

標準 .NET 向けの `MSBuildWorkspace` は、対象を Unity に絞ったので作りません。
