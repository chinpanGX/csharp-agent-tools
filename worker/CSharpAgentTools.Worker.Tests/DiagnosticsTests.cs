using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

namespace CSharpAgentTools.Worker.Tests;

public sealed class DiagnosticsTests : IDisposable
{
    const string AnalyzerHeader = """
        using System.Collections.Immutable;
        using System.Linq;
        using Microsoft.CodeAnalysis;
        using Microsoft.CodeAnalysis.Diagnostics;

        """;

    /// <summary>型の名前の先頭でエラーや警告を決めるアナライザー。</summary>
    static readonly Lazy<string> s_analyzer = Build("TestAnalyzers", AnalyzerHeader + """
        [DiagnosticAnalyzer(LanguageNames.CSharp)]
        public sealed class NameAnalyzer : DiagnosticAnalyzer
        {
            static DiagnosticDescriptor Rule(string id, DiagnosticSeverity severity) =>
                new DiagnosticDescriptor(id, id, id + " on {0}", "Test", severity, true);
            static readonly DiagnosticDescriptor Bad = Rule("TA0001", DiagnosticSeverity.Error);
            static readonly DiagnosticDescriptor End = Rule("TA0002", DiagnosticSeverity.Error);
            static readonly DiagnosticDescriptor Warn = Rule("TA0003", DiagnosticSeverity.Warning);
            static readonly DiagnosticDescriptor Listed = Rule("TA0004", DiagnosticSeverity.Error);
            static readonly DiagnosticDescriptor First = Rule("TA0006", DiagnosticSeverity.Error);
            static readonly DiagnosticDescriptor Nowhere = Rule("TA0005", DiagnosticSeverity.Error);
            public override ImmutableArray<DiagnosticDescriptor> SupportedDiagnostics => ImmutableArray.Create(Bad, End, Warn, Listed, Nowhere, First);
            public override void Initialize(AnalysisContext context)
            {
                context.EnableConcurrentExecution();
                context.ConfigureGeneratedCodeAnalysis(GeneratedCodeAnalysisFlags.None);
                context.RegisterCompilationStartAction(start =>
                {
                    var listed = start.Options.AdditionalFiles.SelectMany(f => f.GetText().ToString().Split('\n')).Select(l => l.Trim()).ToList();
                    var ends = new System.Collections.Concurrent.ConcurrentBag<ISymbol>();
                    start.RegisterSymbolAction(c =>
                    {
                        void Report(DiagnosticDescriptor d, Location at) => c.ReportDiagnostic(Diagnostic.Create(d, at, c.Symbol.Name));
                        var here = c.Symbol.Locations[0];
                        if (c.Symbol.Name.StartsWith("Bad")) Report(Bad, here);
                        if (c.Symbol.Name.StartsWith("Warn")) Report(Warn, here);
                        if (c.Symbol.Name.StartsWith("Nowhere")) Report(Nowhere, Location.None);
                        if (c.Symbol.Name == "First") c.ReportDiagnostic(Diagnostic.Create(First, here, string.Join(",", listed)));
                        if (listed.Contains(c.Symbol.Name)) Report(Listed, here);
                        if (c.Symbol.Name.StartsWith("End")) ends.Add(c.Symbol);
                    }, SymbolKind.NamedType);
                    start.RegisterCompilationEndAction(c =>
                    {
                        foreach (var s in ends) c.ReportDiagnostic(Diagnostic.Create(End, s.Locations[0], s.Name));
                    });
                });
            }
        }
        """);

    static readonly Lazy<string> s_throwing = Build("ThrowingAnalyzers", AnalyzerHeader + """
        [DiagnosticAnalyzer(LanguageNames.CSharp)]
        public sealed class ThrowingAnalyzer : DiagnosticAnalyzer
        {
            static readonly DiagnosticDescriptor Rule = new DiagnosticDescriptor("TT0001", "t", "t", "Test", DiagnosticSeverity.Error, true);
            public override ImmutableArray<DiagnosticDescriptor> SupportedDiagnostics => ImmutableArray.Create(Rule);
            public override void Initialize(AnalysisContext context)
            {
                context.EnableConcurrentExecution();
                context.ConfigureGeneratedCodeAnalysis(GeneratedCodeAnalysisFlags.None);
                context.RegisterSymbolAction(c => throw new System.InvalidOperationException("boom"), SymbolKind.NamedType);
            }
        }
        """);

    static readonly Lazy<string> s_generator = Build("TestGenerators", """
        using Microsoft.CodeAnalysis;
        [Generator]
        public sealed class GoodGenerator : IIncrementalGenerator
        {
            public void Initialize(IncrementalGeneratorInitializationContext context) =>
                context.RegisterPostInitializationOutput(c => c.AddSource("Made.g.cs", "public class Made { public int Value; }"));
        }
        """);

    static readonly Lazy<string> s_badGenerators = Build("BadGenerators", """
        using Microsoft.CodeAnalysis;
        [Generator]
        public sealed class ThrowingGenerator : IIncrementalGenerator
        {
            public void Initialize(IncrementalGeneratorInitializationContext context) =>
                context.RegisterSourceOutput(context.CompilationProvider, (c, x) => throw new System.InvalidOperationException("boom"));
        }
        [Generator]
        public sealed class ReportingGenerator : IIncrementalGenerator
        {
            static readonly DiagnosticDescriptor Rule = new DiagnosticDescriptor("TG0001", "t", "generator says {0}", "Test", DiagnosticSeverity.Error, true);
            public void Initialize(IncrementalGeneratorInitializationContext context) =>
                context.RegisterSourceOutput(context.CompilationProvider, (c, x) =>
                {
                    var type = x.GetTypeByMetadataName("Reported");
                    c.ReportDiagnostic(Diagnostic.Create(Rule, Location.None, "nowhere"));
                    if (type != null) c.ReportDiagnostic(Diagnostic.Create(Rule, type.Locations[0], type.Name));
                    c.AddSource("Broken.g.cs", "class Broken { Missing field; }");
                });
        }
        """);

    /// <summary>追加ファイルの中身だけで診断が変わり、生成物は変わらないジェネレーター。</summary>
    static readonly Lazy<string> s_checkingGenerator = Build("CheckingGenerators", """
        using System.Collections.Immutable;
        using System.Linq;
        using Microsoft.CodeAnalysis;
        [Generator]
        public sealed class CheckingGenerator : IIncrementalGenerator
        {
            static readonly DiagnosticDescriptor Rule = new DiagnosticDescriptor("TG0009", "t", "broken rules", "Test", DiagnosticSeverity.Error, true);
            public void Initialize(IncrementalGeneratorInitializationContext context) =>
                context.RegisterSourceOutput(context.AdditionalTextsProvider.Where(t => t.Path.EndsWith("rules.txt")), (c, t) =>
                {
                    if (t.GetText().ToString() != "ok") c.ReportDiagnostic(Diagnostic.Create(Rule, Location.None));
                });
        }
        """);

    static Lazy<string> Build(string name, string source) => new(() =>
        FakeUnityProject.BuildDll(name, source, typeof(Compilation).Assembly.Location, typeof(CSharpCompilation).Assembly.Location));

    readonly FakeUnityProject _p = new();
    readonly WorkspaceHost _host = new();

    public void Dispose() => _p.Dispose();

    /// <summary>1 つのプロジェクトを作って読み込む。</summary>
    void Load(string source, string properties = "", string items = "")
    {
        _p.Write("Assets/A.cs", source);
        _p.Csproj("Assembly-CSharp", ["Assets/A.cs"], properties: properties, items: items);
        Assert.Equal("ready", _host.Load(_p.Root).State);
    }

    static string Analyzer(params string[] dlls) => string.Concat(dlls.Select(d => $"<Analyzer Include=\"{d}\" />"));

    Task<DiagnosticsResult> Get(params string[] paths) => _host.GetDiagnosticsAsync(paths, 50, CancellationToken.None);

    static string[] Lines(DiagnosticsResult r) => [.. r.Diagnostics.Select(d => $"{d.Path}:{d.Line}:{d.Column} {d.Id}")];

    [Fact]
    public async Task ErrorsOfTheFileAreReturnedInEnglish()
    {
        Load("class A\n{\n    int n = \"text\";\n    void M() { this.Gone(); }\n}\n");

        var r = await Get("Assets/A.cs");

        Assert.Equal(["Assets/A.cs:3:13 CS0029", "Assets/A.cs:4:21 CS1061"], Lines(r));
        Assert.Equal("Cannot implicitly convert type 'string' to 'int'", r.Diagnostics[0].Message);
        Assert.All(r.Diagnostics, d => Assert.Null(d.Projects));
        Assert.Equal(2, r.Total);
        Assert.Empty(r.ProjectErrors);
        Assert.Empty(r.FailedAnalyzers);
    }

    [Fact]
    public async Task WarningsAndSuppressedErrorsAreNotReturnedAndFilesAreNotTouched()
    {
        Load("class A { void M() { int unused; } }\n#pragma warning disable TA0001\nclass Bad1 { }\n#pragma warning restore TA0001\n", items: Analyzer(s_analyzer.Value));
        var before = File.ReadAllBytes(Path.Combine(_p.Root, "Assets/A.cs"));

        var r = await Get("Assets/A.cs");

        Assert.Empty(r.Diagnostics);
        Assert.Equal(0, r.Total);
        Assert.Equal(before, File.ReadAllBytes(Path.Combine(_p.Root, "Assets/A.cs")));
    }

    [Fact]
    public async Task OnlyTheRequestedFilesAreReturnedInOrderUpToTheLimit()
    {
        const string two = "class {0} {{ int b = \"\"; int a = \"\"; }}\n";
        _p.Write("Assets/B.cs", string.Format(two, "B"));
        _p.Write("Assets/A.cs", string.Format(two, "A"));
        _p.Write("Assets/C.cs", string.Format(two, "C"));
        _p.Csproj("Assembly-CSharp", ["Assets/C.cs", "Assets/B.cs", "Assets/A.cs"]);
        _host.Load(_p.Root);

        var r = await _host.GetDiagnosticsAsync(["Assets/B.cs", "Assets/A.cs"], 3, CancellationToken.None);

        Assert.Equal(["Assets/A.cs:1:19 CS0029", "Assets/A.cs:1:31 CS0029", "Assets/B.cs:1:19 CS0029"], Lines(r));
        Assert.Equal(4, r.Total);
    }

    [Fact]
    public async Task ErrorsOfAnalyzersAreReturnedIncludingThoseReportedAtTheEnd()
    {
        Load("class Bad1 { }\nclass End1 { }\nclass Warn1 { }\nclass Nowhere1 { }\n", items: Analyzer(s_analyzer.Value));

        var r = await Get("Assets/A.cs");

        Assert.Equal(["Assets/A.cs:1:7 TA0001", "Assets/A.cs:2:7 TA0002"], Lines(r));
        Assert.Equal(["TA0005: TA0005 on Nowhere1"], r.ProjectErrors);
        Assert.Empty(r.FailedAnalyzers);
    }

    [Fact]
    public async Task FailedAnalyzersAreReportedAndCompilerErrorsAreStillReturned()
    {
        _p.Write("Tools/NotADll.dll", "text");
        Load("class A { int n = \"\"; }\n", items: Analyzer(s_throwing.Value, "Tools/NotADll.dll", "Tools/Gone.dll", s_generator.Value));

        for (var i = 0; i < 2; i++) // 読み込みの失敗は、最初の 1 回しか通知されない
        {
            var r = await Get("Assets/A.cs");
            Assert.Equal(["Assets/A.cs:1:19 CS0029"], Lines(r));
            Assert.Equal(["Gone.dll", "NotADll.dll", "ThrowingAnalyzer"], r.FailedAnalyzers);
        }
    }

    [Fact]
    public async Task GeneratedTypesAreKnown()
    {
        Load("class A { int n = new Made().Value; }\n", items: Analyzer(s_generator.Value));

        var r = await Get("Assets/A.cs");

        Assert.Empty(r.Diagnostics);
        Assert.Empty(r.ProjectErrors);
        Assert.Empty(r.FailedAnalyzers);
    }

    [Fact]
    public async Task ErrorsOfGeneratorsAndInGeneratedCodeAreReported()
    {
        Load("class Reported { }\n", items: Analyzer(s_badGenerators.Value));

        var r = await Get("Assets/A.cs");

        Assert.Equal(["Assets/A.cs:1:7 TG0001"], Lines(r));
        Assert.Equal(["ThrowingGenerator"], r.FailedAnalyzers);
        Assert.Equal(2, r.ProjectErrors.Count);
        Assert.StartsWith("CS0246: ", r.ProjectErrors[0], StringComparison.Ordinal);
        Assert.EndsWith("(in Broken.g.cs)", r.ProjectErrors[0], StringComparison.Ordinal);
        Assert.Equal("TG0001 (from a source generator): generator says nowhere", r.ProjectErrors[1]);
    }

    [Fact]
    public async Task SeveritiesOfTheUnityCsprojAreApplied()
    {
        _p.Write("Team.ruleset", """
            <?xml version="1.0" encoding="utf-8"?>
            <RuleSet Name="Team" ToolsVersion="16.0">
              <Rules AnalyzerId="a" RuleNamespace="a">
                <Rule Id="TA0003" Action="Error" />
                <Rule Id="CS0168" Action="Error" />
              </Rules>
            </RuleSet>
            """);
        const string source = "class Warn1 { void M() { int unused; } }\n";
        const string ruleset = "<CodeAnalysisRuleSet>Team.ruleset</CodeAnalysisRuleSet>";
        Load(source, ruleset, Analyzer(s_analyzer.Value));
        Assert.Equal(["Assets/A.cs:1:7 TA0003", "Assets/A.cs:1:30 CS0168"], Lines(await Get("Assets/A.cs")));

        // 同じファイルのまま csproj だけが変わったときも、読み直す
        Load(source, ruleset + "<NoWarn>0168, TA0009</NoWarn>", Analyzer(s_analyzer.Value));
        Assert.Equal(["Assets/A.cs:1:7 TA0003"], Lines(await Get("Assets/A.cs")));

        Load(source, "<TreatWarningsAsErrors>True</TreatWarningsAsErrors><NoWarn>TA0003</NoWarn>", Analyzer(s_analyzer.Value));
        Assert.Equal(["Assets/A.cs:1:30 CS0168"], Lines(await Get("Assets/A.cs")));

        Load(source, "<WarningsAsErrors>TA0003;$(Other)</WarningsAsErrors>", Analyzer(s_analyzer.Value));
        Assert.Equal(["Assets/A.cs:1:7 TA0003"], Lines(await Get("Assets/A.cs")));
    }

    [Theory]
    // 期待値は csc と同じ。ruleset の Warning も、TreatWarningsAsErrors ではエラーになる
    [InlineData("<TreatWarningsAsErrors>true</TreatWarningsAsErrors><CodeAnalysisRuleSet>Warn.ruleset</CodeAnalysisRuleSet>", new[] { "CS0168" })]
    [InlineData("<TreatWarningsAsErrors>true</TreatWarningsAsErrors><WarningsNotAsErrors>0168</WarningsNotAsErrors>", new string[0])]
    [InlineData("<WarningsAsErrors>CS0168</WarningsAsErrors><NoWarn>168</NoWarn>", new string[0])]
    [InlineData("<Nullable>enable</Nullable><WarningsAsErrors>nullable</WarningsAsErrors>", new[] { "CS8603" })]
    [InlineData("<Nullable>enable</Nullable><TreatWarningsAsErrors>true</TreatWarningsAsErrors><NoWarn>nullable</NoWarn>", new[] { "CS0168" })]
    public async Task SeverityOptionsAreCombinedAsTheCompilerDoes(string properties, string[] expected)
    {
        _p.Write("Warn.ruleset", """
            <?xml version="1.0" encoding="utf-8"?>
            <RuleSet Name="Warn" ToolsVersion="16.0"><Rules AnalyzerId="a" RuleNamespace="a"><Rule Id="CS0168" Action="Warning" /></Rules></RuleSet>
            """);
        Load("class A { void M() { int unused; } string N() { return null; } }\n", properties);

        Assert.Equal(expected, (await Get("Assets/A.cs")).Diagnostics.Select(d => d.Id));
    }

    [Fact]
    public async Task ChangedIncludeOfTheRulesetIsAppliedByAReload()
    {
        void Rules(string action) => _p.Write("Inner.ruleset", $"""
            <?xml version="1.0" encoding="utf-8"?>
            <RuleSet Name="Inner" ToolsVersion="16.0"><Rules AnalyzerId="a" RuleNamespace="a"><Rule Id="CS0168" Action="{action}" /></Rules></RuleSet>
            """);
        Rules("None");
        _p.Write("Outer.ruleset", """
            <?xml version="1.0" encoding="utf-8"?>
            <RuleSet Name="Outer" ToolsVersion="16.0"><Include Path="Inner.ruleset" Action="Default" /></RuleSet>
            """);
        Load("class A { void M() { int unused; } }\n", "<CodeAnalysisRuleSet>Outer.ruleset</CodeAnalysisRuleSet>");
        Assert.Empty((await Get("Assets/A.cs")).Diagnostics);

        Rules("Error");
        _host.Load(_p.Root);

        Assert.Equal(["CS0168"], (await Get("Assets/A.cs")).Diagnostics.Select(d => d.Id));
    }

    [Theory]
    [InlineData("all")]
    [InlineData("implementations")]
    public async Task MissingAnalyzerDoesNotBreakTheReferenceSearch(string kind)
    {
        Load("class A { public virtual void M() { } }\nclass B : A { public override void M() { } }\n", items: Analyzer("Tools/Gone.dll"));

        var r = await _host.FindReferencesAsync("Assets/A.cs", 1, 31, kind, CancellationToken.None);

        Assert.Contains(r.References, x => x.Line == 2);
        Assert.Equal(["Gone.dll"], (await Get("Assets/A.cs")).FailedAnalyzers);
    }

    [Fact]
    public async Task MissingAnalyzerDoesNotBreakTheReferenceSearchInDotnet()
    {
        using var probe = DotnetProbe.Create();
        probe.Write("Directory.Build.props", "<Project><ItemGroup><Analyzer Include=\"$(MSBuildThisFileDirectory)Gone.dll\" /></ItemGroup></Project>");
        Assert.Equal("ready", _host.LoadDotnet(probe.Root, [DotnetProbe.Slnx]).State);
        var column = File.ReadAllLines(probe.Full("Lib/Base.cs"))[4].IndexOf("Run", StringComparison.Ordinal) + 1;

        var r = await _host.FindReferencesAsync("Lib/Base.cs", 5, column, "all", CancellationToken.None);

        Assert.Contains(r.References, x => x.Path == "App/Derived.cs");
        Assert.Equal(["Gone.dll"], (await Get("Lib/Base.cs")).FailedAnalyzers);
    }

    [Fact]
    public async Task ErrorsOfGeneratorsFollowTheAdditionalFiles()
    {
        _p.Write("rules.txt", "ok");
        Load("class A { }\n", items: Analyzer(s_checkingGenerator.Value) + "<AdditionalFiles Include=\"rules.txt\" />");
        Assert.Empty((await Get("Assets/A.cs")).ProjectErrors);

        _p.Write("rules.txt", "broken");
        Assert.Single((await Get("Assets/A.cs")).ProjectErrors);

        _p.Write("rules.txt", "ok");
        Assert.Empty((await Get("Assets/A.cs")).ProjectErrors);
    }

    [Fact]
    public async Task DeletedFilesAreLeftOutWithoutANotification()
    {
        _p.Write("Assets/A.cs", "class A { }\n");
        _p.Write("Assets/B.cs", "class B { A a; }\n");
        _p.Csproj("Assembly-CSharp", ["Assets/A.cs", "Assets/B.cs"]);
        _host.Load(_p.Root);
        File.Delete(Path.Combine(_p.Root, "Assets/A.cs"));

        Assert.Equal(["Assets/B.cs:1:11 CS0246"], Lines(await Get("Assets/B.cs")));
    }

    [Fact]
    public void UnreadableRulesetIsReportedByTheLoad()
    {
        _p.Write("Assets/A.cs", "class A { }\n");
        _p.Csproj("Assembly-CSharp", ["Assets/A.cs"], properties: "<CodeAnalysisRuleSet>Gone.ruleset</CodeAnalysisRuleSet>");

        var status = _host.Load(_p.Root);

        Assert.Equal("degraded", status.State);
        Assert.Contains("Gone.ruleset", Assert.Single(status.Warnings), StringComparison.Ordinal);
    }

    [Fact]
    public async Task AdditionalFilesAreReadFromDiskOnEveryCall()
    {
        _p.Write("Rules/names.txt", "Alpha\n");
        Load("class Alpha { }\nclass Beta { }\n", items: Analyzer(s_analyzer.Value) + "<AdditionalFiles Include=\"Rules\\names.txt\" /><AdditionalFiles Include=\"Rules\\gone.txt\" />");

        var r = await Get("Assets/A.cs");
        Assert.Equal(["Assets/A.cs:1:7 TA0004"], Lines(r));
        Assert.Contains("gone.txt", Assert.Single(r.ProjectErrors), StringComparison.Ordinal);

        _p.Write("Rules/names.txt", "Beta\n");
        Assert.Equal(["Assets/A.cs:2:7 TA0004"], Lines(await Get("Assets/A.cs")));
    }

    [Fact]
    public async Task AdditionalFilesKeepTheOrderOfUnityBuildsWithTheProjectPathFirst()
    {
        var names = Enumerable.Range(0, 8).Select(i => $"Rules/{i}.txt").ToList();
        foreach (var name in names)
        {
            _p.Write(name, name);
        }
        Load("class First { }\n", items: Analyzer(s_analyzer.Value) + string.Concat(names.Select(n => $"<AdditionalFiles Include=\"{n}\" />")));

        var r = await Get("Assets/A.cs");

        Assert.Equal($"TA0006 on {string.Join(',', names.Prepend(_p.Root))}", Assert.Single(r.Diagnostics).Message);
        Assert.Empty(r.ProjectErrors);
    }

    [Fact]
    public async Task EditorconfigIsNotAppliedInUnity()
    {
        _p.Write(".editorconfig", "root = true\n[*.cs]\ndotnet_diagnostic.CS0168.severity = error\n");
        Load("class A { void M() { int unused; } }\n");

        Assert.Empty((await Get("Assets/A.cs")).Diagnostics);
    }

    [Fact]
    public async Task TheTextOnDiskIsUsedWithoutANotification()
    {
        Load("class A { }\n");
        _p.Write("Assets/A.cs", "class A { int n = \"\"; }\n");

        Assert.Equal(["Assets/A.cs:1:19 CS0029"], Lines(await Get("Assets/A.cs")));
    }

    [Fact]
    public async Task FilesMissingFromTheCsprojAreCheckedInAGuessedProjectWithoutChangingTheWorkspace()
    {
        Load("class A { }\n");
        _p.Write("Assets/New.cs", "class New { A a; int n = \"\"; }\n");

        var r = await Get("Assets/A.cs", "Assets/New.cs");
        Assert.Equal(["Assets/New.cs:1:26 CS0029"], Lines(r));
        Assert.Equal([new GuessedFile("Assets/New.cs", "Assembly-CSharp")], r.Guessed);
        Assert.Empty(r.NotInProject);
        Assert.Single(_host.Solution!.Projects.Single().Documents); // ほかのツールの答えを変えない

        // 監視の通知で足したあとも、推測したことを知らせる
        _host.FilesChanged(["Assets/New.cs"]);
        Assert.Equal([new GuessedFile("Assets/New.cs", "Assembly-CSharp")], (await Get("Assets/New.cs")).Guessed);
    }

    [Fact]
    public async Task ErrorsOfOnlySomeProjectsHaveTheirNames()
    {
        _p.Write("Assets/S.cs", "class S\n{\n    int n = \"\";\n#if ONE\n    Gone g;\n#else\n    int ok;\n#endif\n#if NEVER\n    int x;\n#endif\n}\n");
        _p.Csproj("One", ["Assets/S.cs"], defines: "ONE");
        _p.Csproj("Two", ["Assets/S.cs"], defines: "TWO");
        _host.Load(_p.Root);

        var r = await Get("Assets/S.cs");

        Assert.Equal(["Assets/S.cs:3:13 CS0029", "Assets/S.cs:5:5 CS0246"], Lines(r));
        Assert.Null(r.Diagnostics[0].Projects);
        Assert.Equal(["One"], r.Diagnostics[1].Projects);
        // ONE の分岐も else も、どちらかのプロジェクトで調べている
        Assert.Equal((1, 1), (r.InactiveBranches, r.InactiveFiles));
    }

    [Fact]
    public async Task DotnetUsesEveryTargetAndTheSettingsOfMsbuild()
    {
        using var probe = DotnetProbe.Create();
        probe.Write("Lib/Errors.cs", "class Errors\n{\n    int n = \"\";\n#if NET8_0\n    Gone g;\n#endif\n    void M() { int unused; }\n}\n");
        probe.Write(".editorconfig", "root = true\n[*.cs]\ndotnet_diagnostic.CS0168.severity = error\n");
        Assert.Equal("ready", _host.LoadDotnet(probe.Root, [DotnetProbe.Slnx]).State);

        var r = await Get("Lib/Errors.cs", "Lib/Greeter.cs", "Tools/Excluded/Old.cs");

        Assert.Equal(["Lib/Errors.cs:3:13 CS0029", "Lib/Errors.cs:5:5 CS0246", "Lib/Errors.cs:7:20 CS0168"], Lines(r));
        Assert.Equal([null, "Lib(net8.0)", null], r.Diagnostics.Select(d => d.Projects?.Single()));
        Assert.Equal(["Tools/Excluded/Old.cs"], r.NotInProject);
        Assert.Empty(r.FailedAnalyzers);
        Assert.Empty(r.ProjectErrors);
        Assert.Empty(r.Guessed);

        // 監視は .editorconfig の変更を知らせない
        probe.Write(".editorconfig", "root = true\n");
        Assert.Equal(["Lib/Errors.cs:3:13 CS0029", "Lib/Errors.cs:5:5 CS0246"], Lines(await Get("Lib/Errors.cs")));
    }
}
