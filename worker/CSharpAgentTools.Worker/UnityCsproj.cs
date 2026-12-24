// Unity が生成した旧形式の .csproj を、MSBuild を使わずに XML から読む。
// Phase 0 の検証ツール（spikes/RoslynUnityProbe）から移したもの。
// csproj は全 PropertyGroup の値を Condition を見ずにまとめて読む（Unity の csproj は構成が 1 つなので足りる）。

using System.Reflection;
using System.Runtime.Loader;
using System.Xml.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Diagnostics;

namespace CSharpAgentTools.Worker;

/// <summary>Unity が生成した .csproj から、AdhocWorkspace に必要な要素だけを読む。</summary>
internal sealed record UnityCsproj(
    string Path,
    string Name,
    string AssemblyName,
    bool IsSdkStyle,
    IReadOnlyList<string> Compile,
    IReadOnlyList<string> HintPaths,
    IReadOnlyList<string> ProjectReferences,
    IReadOnlyList<string> Analyzers,
    IReadOnlyList<string> DefineConstants,
    string? LangVersion,
    string? Nullable,
    bool AllowUnsafeBlocks,
    IReadOnlyList<string> AdditionalFiles,
    IReadOnlyList<string> NoWarn,
    IReadOnlyList<string> WarningsAsErrors,
    bool TreatWarningsAsErrors,
    string? RuleSet)
{
    /// <summary>ruleset、警告をエラーにする指定、<c>NoWarn</c> の順に当てる(あとのものを優先する)。</summary>
    public CSharpCompilationOptions ApplySeverities(CSharpCompilationOptions options)
    {
        var general = ReportDiagnostic.Default;
        var specific = new Dictionary<string, ReportDiagnostic>(StringComparer.OrdinalIgnoreCase);
        if (RuleSet is { } path)
        {
            var rules = Microsoft.CodeAnalysis.RuleSet.LoadEffectiveRuleSetFromFile(path);
            general = rules.GeneralDiagnosticOption;
            foreach (var (id, severity) in rules.SpecificDiagnosticOptions)
            {
                specific[id] = severity;
            }
        }
        foreach (var id in WarningsAsErrors)
        {
            specific[id] = ReportDiagnostic.Error;
        }
        foreach (var id in NoWarn)
        {
            specific[id] = ReportDiagnostic.Suppress;
        }
        return options
            .WithGeneralDiagnosticOption(TreatWarningsAsErrors ? ReportDiagnostic.Error : general)
            .WithSpecificDiagnosticOptions(specific);
    }

    public static UnityCsproj Load(string path)
    {
        var dir = System.IO.Path.GetDirectoryName(path)!;
        var doc = XDocument.Load(path);
        // 旧形式は MSBuild 名前空間付き、SDK 形式は名前空間なし。LocalName で両方を扱う。
        IEnumerable<XElement> All(string name) => doc.Descendants().Where(e => e.Name.LocalName == name);
        string? Last(string name) => All(name).Select(e => e.Value.Trim()).LastOrDefault(v => v.Length > 0);
        string Full(string p) => System.IO.Path.GetFullPath(System.IO.Path.Combine(dir, p.Replace('\\', System.IO.Path.DirectorySeparatorChar)));
        IReadOnlyList<string> Includes(string name) => All(name).Select(e => e.Attribute("Include")?.Value).OfType<string>().Select(Full).ToList();

        var defines = All("DefineConstants")
            .SelectMany(e => e.Value.Split(';', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
            .Where(s => !s.StartsWith("$(", StringComparison.Ordinal))
            .Distinct(StringComparer.Ordinal)
            .ToList();

        // 数字だけの ID は、コンパイラの診断
        IReadOnlyList<string> Ids(string element) => All(element)
            .SelectMany(e => e.Value.Split([';', ',', ' ', '\t', '\r', '\n'], StringSplitOptions.RemoveEmptyEntries))
            .Where(s => !s.StartsWith("$(", StringComparison.Ordinal))
            .Select(s => int.TryParse(s, out var number) ? $"CS{number:D4}" : s)
            .Distinct(StringComparer.OrdinalIgnoreCase)
            .ToList();

        var name = System.IO.Path.GetFileNameWithoutExtension(path);
        return new UnityCsproj(
            path,
            name,
            Last("AssemblyName") ?? name,
            doc.Root?.Attribute("Sdk") is not null,
            Includes("Compile"),
            All("Reference").Select(e => e.Elements().FirstOrDefault(c => c.Name.LocalName == "HintPath")?.Value.Trim())
                .OfType<string>().Where(s => s.Length > 0).Select(Full).ToList(),
            Includes("ProjectReference"),
            Includes("Analyzer"),
            defines,
            Last("LangVersion"),
            Last("Nullable"),
            string.Equals(Last("AllowUnsafeBlocks"), "true", StringComparison.OrdinalIgnoreCase),
            Includes("AdditionalFiles"),
            Ids("NoWarn"),
            Ids("WarningsAsErrors"),
            string.Equals(Last("TreatWarningsAsErrors"), "true", StringComparison.OrdinalIgnoreCase),
            Last("CodeAnalysisRuleSet") is { } ruleSet ? Full(ruleSet) : null);
    }
}

/// <summary>
/// アナライザー / ソースジェネレーターの DLL を読み込む。依存 DLL は同じフォルダから探す。
/// Microsoft.CodeAnalysis 本体はこのプロセスが読み込んだもの（新しい版）を使う。
/// </summary>
internal sealed class DirectoryAnalyzerLoader : IAnalyzerAssemblyLoader
{
    private readonly HashSet<string> _directories = new(StringComparer.OrdinalIgnoreCase);

    public DirectoryAnalyzerLoader()
    {
        AssemblyLoadContext.Default.Resolving += (context, name) =>
        {
            string[] directories;
            lock (_directories)
            {
                directories = [.. _directories];
            }
            foreach (var dir in directories)
            {
                var candidate = Path.Combine(dir, name.Name + ".dll");
                if (File.Exists(candidate)) return context.LoadFromAssemblyPath(candidate);
            }
            return null;
        };
    }

    public void AddDependencyLocation(string fullPath)
    {
        if (Path.GetDirectoryName(fullPath) is { } dir)
        {
            lock (_directories)
            {
                _directories.Add(dir);
            }
        }
    }

    public Assembly LoadFromPath(string fullPath)
    {
        AddDependencyLocation(fullPath);
        return AssemblyLoadContext.Default.LoadFromAssemblyPath(fullPath);
    }
}
