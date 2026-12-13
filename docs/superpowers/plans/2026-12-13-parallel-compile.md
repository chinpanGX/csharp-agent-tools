# 検索に要るプロジェクトを並列にコンパイルする 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 参照の検索の前に、検索が要るプロジェクトを依存の段ごとに並列でコンパイルし、起動直後・読み直し直後の最初の検索を速くする。

**Architecture:** `ReferenceFinder.FindAsync` が関係するシンボルを求めたあと、新しい `Precompiler.CompileAsync` で、それらのソースのプロジェクトと、推移的にそれに依存するプロジェクト(と、その依存)を `ProjectDependencyGraph` で段に分ける。各段を `Parallel.ForEachAsync`(並列数 `Environment.ProcessorCount`)で `GetCompilationAsync` してから、今までどおり検索する。結果には手を加えない。

**Tech Stack:** C# / Roslyn 5.12.0(`Microsoft.CodeAnalysis.Workspaces`)、xUnit

**Spec:** `docs/superpowers/specs/2026-12-13-parallel-compile-design.md`

## Global Constraints

- 常に動く事前コンパイルはしない。検索が来たときだけコンパイルする。
- 並列数は `Environment.ProcessorCount`。
- 検索結果(ファイル・行・種類・見出し行)を変えない。結果が欠けうる絞り込み(プロジェクトや参照 DLL を減らす)はしない。
- 制限時間は変えない。取り消しは並列のコンパイルにも伝える。
- **Task 1 の計測で、コンパイルが直列で詰まっていると確かめられなければ、Task 2 以降はしない。** 結果を利用者に報告して止める。
- 実在の非公開プロジェクトの名前・パスは書かない。計測は `docs/benchmark.md` の Unity(145 プロジェクト)で行う。

## Review Focus

- 取り消し済みのトークン: `CompileAsync` が `OperationCanceledException` を投げ、検索全体も取り消される(Task 2 のテスト `Canceled_Throws`)。
- 依存の循環(壊れた csproj): Roslyn は循環を読み込まないが、段に分けられない集合が来ても無限ループせず、残りを最後の段に入れる(Task 2 のテスト `Levels_Cycle_PutsRestInLastLevel`)。
- DLL だけにあるシンボル(`object.ToString()` など): ソースのプロジェクトがないので、全プロジェクトを対象にする(Task 2 のテスト `Targets_MetadataSymbol_AllProjects`)。
- 1 プロジェクトのコンパイルが例外を投げる: 検索の前処理なので、握りつぶさずに今の検索と同じく失敗させる(Roslyn の `GetCompilationAsync` は通常は投げない。テストは足さない)。
- 結果が変わらないこと: 既存の `ReferenceFinderTests` / `HierarchySearchTests` / `CrossAssemblyReferenceTests` / `MultiTargetReferenceTests` がそのまま通る(Task 2 Step 6)。

---

### Task 1: 計測(作るかどうかを決める)

**Files:**
- Create(コミットしない): スクラッチパッドに使い捨てのコンソール `CompileProbe`(`worker/CSharpMcp.Worker` を参照)

- [ ] **Step 1: 計測用の Unity プロジェクトを作る**

Run: `python bench/make_unity_project.py --unity "C:/Program Files/Unity/Hub/Editor/6000.6.10f1/Editor" --out C:/Work/csharp-mcp/unity/project`
Expected: csproj が 145 個前後できる

- [ ] **Step 2: 使い捨てのコンソールで、次の 3 つを各 3 回測る(毎回プロセスを起動し直す)**

1. `WorkspaceHost.Load` のあと、全プロジェクトを 1 つずつ(依存の順に)`GetCompilationAsync` した合計時間
2. 同じく、依存の段ごとに `Parallel.ForEachAsync` で並列にした合計時間
3. `C:/Work/csharp-mcp/unity/symbols.json` の先頭 12 個の参照検索を、(a) そのまま、(b) 段ごとの並列コンパイルを先にしてから、行った時間と結果の一致

時間のほかに、プロセスの CPU 時間 ÷ 経過時間(何コア使ったか)と、最大のメモリ(`Process.PeakWorkingSet64`)を記録する。

- [ ] **Step 3: 判定する**

3(b) が 3(a) より中央値で明らかに速く(目安 20% 以上)、結果がすべて一致すれば Task 2 へ。そうでなければ、数字を利用者に報告して止める。

---

### Task 2: `Precompiler` を作り、参照の検索の前に使う

**Files:**
- Create: `worker/CSharpMcp.Worker/Precompiler.cs`
- Modify: `worker/CSharpMcp.Worker/ReferenceFinder.cs`(`FindAsync` の `related` を求めたあと、検索の前)
- Test: `worker/CSharpMcp.Worker.Tests/PrecompilerTests.cs`

**Interfaces:**
- Produces:
  - `internal static IReadOnlyList<IReadOnlyList<ProjectId>> Precompiler.Levels(Solution solution, IEnumerable<ProjectId> projects)`: `projects` とその推移的な依存を、依存が先の段に来るよう分ける。
  - `internal static IReadOnlyCollection<ProjectId> Precompiler.Targets(Solution solution, IEnumerable<ISymbol> symbols)`: シンボルのソースのプロジェクトと、推移的にそれに依存するプロジェクト。ソースにないシンボルが 1 つでもあれば全プロジェクト。
  - `internal static Task Precompiler.CompileAsync(Solution solution, IEnumerable<ProjectId> projects, CancellationToken ct)`: 段ごとに並列(`MaxDegreeOfParallelism = Environment.ProcessorCount`)でコンパイルする。

- [ ] **Step 1: 失敗するテストを書く**(プロジェクトは `AdhocWorkspace` で作る。ソースは空のクラス 1 つずつでよい)

```csharp
[Fact] public void Levels_DependenciesComeFirst()
// A ← B ← C(C が B を、B が A を参照)、D は独立。Levels(solution, [C, D]) == [[A, D], [B], [C]](段の中の順は問わない)

[Fact] public void Levels_Cycle_PutsRestInLastLevel()
// ProjectDependencyGraph を経ずに Levels の内部の手続きへ循環する依存(A→B→A)を渡すと、終わって A と B が最後の段に入る

[Fact] public void Targets_SourceSymbol_DefiningAndDependents()
// A のクラスのシンボル → {A, B, C}(D は入らない)

[Fact] public void Targets_MetadataSymbol_AllProjects()
// object.ToString() → {A, B, C, D}

[Fact] public async Task CompileAsync_CompilesAllLevels()
// CompileAsync(solution, [C]) のあと、A・B・C は project.TryGetCompilation(out _) が true、D は false

[Fact] public async Task Canceled_Throws()
// 取り消し済みのトークンで await Assert.ThrowsAnyAsync<OperationCanceledException>
```

循環のテストのために、段に分ける手続きは `Levels(IReadOnlyDictionary<ProjectId, IReadOnlyCollection<ProjectId>> dependencies)` の多重定義として切り出し、公開の `Levels(Solution, ...)` はそれを呼ぶ。

- [ ] **Step 2: 失敗を確かめる**

Run: `dotnet test worker/CSharpMcp.Worker.Tests -c Release --filter PrecompilerTests`
Expected: FAIL(`Precompiler` がない)

- [ ] **Step 3: `Precompiler.cs` を実装する**

段に分けるのは、未処理の依存が残っていないものを繰り返し取り出す方法(Kahn)。取り出せるものがなくなっても残っていれば(循環)、残りを最後の段にまとめて終える。

- [ ] **Step 4: テストが通るのを確かめる**

Run: `dotnet test worker/CSharpMcp.Worker.Tests -c Release --filter PrecompilerTests`
Expected: PASS

- [ ] **Step 5: `ReferenceFinder.FindAsync` から呼ぶ**

`related` を作ったあと(`kind == "implementations"` のときは `symbols` で)、検索の前に `await Precompiler.CompileAsync(solution, Precompiler.Targets(solution, symbols.Concat(related.Values)), ct);` を入れる。理由をコメント 1 行で書く。

- [ ] **Step 6: 既存のテストがすべて通るのを確かめる(結果が変わらないこと)**

Run: `dotnet test worker/CSharpMcp.Worker.Tests -c Release`
Expected: すべて PASS

- [ ] **Step 7: コミット**

```bash
git add worker/CSharpMcp.Worker/Precompiler.cs worker/CSharpMcp.Worker/ReferenceFinder.cs worker/CSharpMcp.Worker.Tests/PrecompilerTests.cs
git commit -m "ワーカー: 参照の検索の前に、要るプロジェクトを依存の段ごとに並列でコンパイルする"
```

---

### Task 3: 実規模で比べて、PR を出す

- [ ] **Step 1: CLAUDE.md の「コマンド」をすべて通す**

- [ ] **Step 2: ベンチマークを測る**

`docs/benchmark.md` の手順で、`main` と `pr` を交互に 4 回ずつ(`main 1; pr 1; pr 2; main 2; ...`)。
起動直後の検索の中央値と最大、続けて使う場面、CPU とメモリを比べる。

- [ ] **Step 3: 結果の一致を確かめる**

`main` と `pr` の参照検索の結果(ファイル・行・種類・見出し行)が、40 シンボルすべてで一致すること。違いが出たら採用しない。

- [ ] **Step 4: 読み直し・編集のあとも測る**

csproj を再生成したあと、スクリプトを 1 つ足したあとの、最初の参照検索の時間を `main` と `pr` で比べる(各 3 回)。

- [ ] **Step 5: push して PR を作る**

PR 本文(日本語)に、Task 1 の計測、`bench/compare.py` の表、Step 3・4 の結果を載せる。遅くなった場面も載せる。
`requesting-code-review` でレビューし、`CI OK` が緑になってから squash でマージする。計測用のプロジェクト(`C:/Work/csharp-mcp/unity/project`)は消す。
