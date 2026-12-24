using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Text;

namespace CSharpAgentTools.Worker;

/// <summary>ソースの中の位置。行と列は 1 始まり（列は UTF-16 のコード単位）。</summary>
public sealed record SourcePlace(string Path, int Line, int Column);

/// <param name="Name">完全修飾名。メソッドは型引数と引数の型を含む。</param>
/// <param name="ContainingType">宣言している型の完全修飾名。拡張メソッドなら、それを宣言した static クラス。</param>
/// <param name="Locations">ソースの定義の場所。DLL のシンボルなら空。</param>
/// <param name="MoreLocations">上限を超えたので <paramref name="Locations"/> に入れなかった数。</param>
public sealed record ResolvedSymbol(
    string Name,
    string Kind,
    string? ContainingType,
    string? Assembly,
    IReadOnlyList<SourcePlace> Locations,
    int MoreLocations = 0);

/// <param name="Type">式の型。型がなければ null（名前空間、メソッドグループなど）。</param>
/// <param name="BaseTypes">基底型。近いものから順。</param>
/// <param name="Error">その位置のコンパイルエラーか、解決できない型の説明。なければ null。</param>
/// <param name="Projects">この答えになったプロジェクト。すべてのプロジェクトで同じなら null。</param>
public sealed record ExpressionAnswer(
    string Expression,
    string? Type,
    IReadOnlyList<string> BaseTypes,
    ResolvedSymbol? Symbol,
    string? Error,
    IReadOnlyList<string>? Projects);

/// <param name="Reloading">.NET で、読み直しの組み立て中なので前の中身で答えたなら true。そうでなければ null。</param>
public sealed record ExpressionResult(IReadOnlyList<ExpressionAnswer> Answers, bool? Reloading = null);

/// <summary>ある位置の式の型と、名前の解決先を調べる。</summary>
internal static class ExpressionInspector
{
    const int MaxExpressionChars = 120;
    const int MaxLocations = 10;

    static readonly SymbolDisplayFormat s_type = SymbolDisplayFormat.CSharpErrorMessageFormat
        .WithGlobalNamespaceStyle(SymbolDisplayGlobalNamespaceStyle.Omitted)
        .WithMiscellaneousOptions(
            SymbolDisplayMiscellaneousOptions.UseSpecialTypes
            | SymbolDisplayMiscellaneousOptions.EscapeKeywordIdentifiers
            | SymbolDisplayMiscellaneousOptions.IncludeNullableReferenceTypeModifier);

    public static async Task<ExpressionResult> InspectAsync(
        string root, Solution solution, string path, int line, int column, CancellationToken ct)
    {
        // 同じファイルが複数のプロジェクト（ターゲット）に入るときは、すべてで調べる
        var documents = WorkspaceHost.FindDocuments(solution, WorkspaceHost.FullPath(root, path)).ToList();
        if (documents.Count == 0)
        {
            throw new RpcException(RpcException.RequestFailed, $"{path} is not in any loaded project");
        }
        var text = await documents[0].GetTextAsync(ct);
        if (line < 1 || line > text.Lines.Count)
        {
            throw new RpcException(RpcException.InvalidParams, $"line {line} is out of range (1-{text.Lines.Count})");
        }
        var textLine = text.Lines[line - 1];
        if (column < 1 || column - 1 > textLine.Span.Length)
        {
            throw new RpcException(RpcException.InvalidParams, $"column {column} is out of range on line {line}");
        }
        var position = textLine.Start + column - 1;
        await Precompiler.CompileAsync(solution, documents.Select(d => d.Project.Id), ct);

        var answers = new List<(ExpressionAnswer Answer, List<string> Projects)>();
        foreach (var document in documents)
        {
            if (await InspectAsync(root, solution, document, position, ct) is not { } answer)
            {
                continue; // このプロジェクトでは #if の無効な分岐
            }
            var same = answers.FirstOrDefault(a => Same(a.Answer, answer));
            if (same.Projects is { } projects)
            {
                projects.Add(document.Project.Name);
            }
            else
            {
                answers.Add((answer, [document.Project.Name]));
            }
        }
        if (answers.Count == 0)
        {
            var root0 = await documents[0].GetSyntaxRootAsync(ct);
            if (root0?.FindTrivia(position).IsKind(SyntaxKind.DisabledTextTrivia) == true)
            {
                throw new RpcException(RpcException.RequestFailed, $"{path}:{line}:{column} is in an inactive #if branch");
            }
            throw new RpcException(RpcException.RequestFailed, $"no expression or name at {path}:{line}:{column}");
        }
        var everywhere = answers.Count == 1 && answers[0].Projects.Count == documents.Count;
        return new ExpressionResult([.. answers.Select(a => everywhere ? a.Answer : a.Answer with { Projects = a.Projects })]);
    }

    /// <summary>record の比較は、リストの中身を比べない。</summary>
    static bool Same(ExpressionAnswer a, ExpressionAnswer b) =>
        a.Expression == b.Expression
        && a.Type == b.Type
        && a.Error == b.Error
        && a.BaseTypes.SequenceEqual(b.BaseTypes)
        && a.Symbol?.Name == b.Symbol?.Name
        && a.Symbol?.Kind == b.Symbol?.Kind
        && a.Symbol?.ContainingType == b.Symbol?.ContainingType
        && a.Symbol?.Assembly == b.Symbol?.Assembly
        && (a.Symbol?.Locations ?? []).SequenceEqual(b.Symbol?.Locations ?? []);

    static async Task<ExpressionAnswer?> InspectAsync(string root, Solution solution, Document document, int position, CancellationToken ct)
    {
        var tree = await document.GetSyntaxRootAsync(ct);
        var model = await document.GetSemanticModelAsync(ct);
        if (tree is null || model is null || Target(tree, position) is not { } target)
        {
            return null;
        }
        var (node, name) = target;
        var errorSpan = name;
        ISymbol? symbol;
        ITypeSymbol? type;
        if (node is ExpressionSyntax expression)
        {
            symbol = model.GetSymbolInfo(expression, ct).Symbol;
            // メソッドの名前は、呼び出しの全体の型にする。デリゲートの変数は、変数の型のまま
            var typed = symbol is null or IMethodSymbol ? WithCall(expression) : expression;
            if (symbol is null)
            {
                errorSpan = typed.Span; // 引数が合わない呼び出しでは、エラーの場所が引数になる
            }
            type = model.GetTypeInfo(typed, ct).Type ?? symbol as ITypeSymbol;
        }
        else
        {
            symbol = model.GetDeclaredSymbol(node, ct);
            type = symbol switch
            {
                ILocalSymbol s => s.Type,
                IParameterSymbol s => s.Type,
                IFieldSymbol s => s.Type,
                IPropertySymbol s => s.Type,
                IEventSymbol s => s.Type,
                IMethodSymbol s => s.ReturnType,
                ITypeSymbol s => s,
                _ => null,
            };
        }
        var diagnostic = model.GetDiagnostics(errorSpan, ct)
            .Where(d => d.Severity == DiagnosticSeverity.Error && d.Location.SourceSpan.IntersectsWith(errorSpan))
            .OrderByDescending(d => d.Location.SourceSpan.IntersectsWith(name))
            .FirstOrDefault();
        // 解決できない型は、宣言の側にだけエラーが出る。使う側でも知らせないと、基底型の一覧が欠けたことに気づけない
        var errors = new[]
        {
            diagnostic is null ? null : $"{diagnostic.Id}: {diagnostic.GetMessage(System.Globalization.CultureInfo.InvariantCulture)}",
            Unresolved(type),
        }.OfType<string>().ToList();
        var error = errors.Count == 0 ? null : string.Join("; ", errors);
        if (type is IErrorTypeSymbol)
        {
            type = null;
        }
        if (symbol is null && type is null && error is null)
        {
            return null;
        }
        var bases = new List<string>();
        for (var b = BaseOf(type); b is not null; b = BaseOf(b))
        {
            bases.Add(b.ToDisplayString(s_type));
        }
        var shown = string.Join(' ', node.ToString().Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        return new ExpressionAnswer(
            shown.Length > MaxExpressionChars ? shown[..MaxExpressionChars] + "..." : shown,
            type?.ToDisplayString(s_type),
            bases,
            symbol is null ? null : Describe(root, solution, symbol),
            error,
            null);
    }

    /// <summary>メソッドの名前なら、それを呼ぶ式の全体。呼んでいなければ、渡した式のまま。</summary>
    static ExpressionSyntax WithCall(ExpressionSyntax name)
    {
        var callee = name.Parent switch
        {
            MemberAccessExpressionSyntax access when access.Name == name => access,
            MemberBindingExpressionSyntax binding when binding.Name == name => binding,
            _ => name,
        };
        return callee.Parent is InvocationExpressionSyntax call && call.Expression == callee ? call : callee;
    }

    /// <summary>型か基底型に、解決できない型があれば、その説明。</summary>
    static string? Unresolved(ITypeSymbol? type)
    {
        for (var t = type; t is not null; t = BaseOf(t))
        {
            if (FindUnresolved(t) is { } missing)
            {
                var what = ReferenceEquals(t, type) ? "type" : "base type";
                return $"the {what} '{missing.ToDisplayString(s_type)}' could not be resolved";
            }
        }
        return null;
    }

    /// <summary>基底型。型引数なら、制約に書かれたクラス。</summary>
    static ITypeSymbol? BaseOf(ITypeSymbol? type) =>
        type is ITypeParameterSymbol parameter
            ? parameter.ConstraintTypes
                .Select(c => c is ITypeParameterSymbol ? BaseOf(c) : c.TypeKind is TypeKind.Class or TypeKind.Error ? c : null)
                .FirstOrDefault(c => c is not null)
            : type?.BaseType;

    static IErrorTypeSymbol? FindUnresolved(ITypeSymbol? type) => type switch
    {
        IErrorTypeSymbol e => e,
        IArrayTypeSymbol a => FindUnresolved(a.ElementType),
        INamedTypeSymbol n => n.TypeArguments.Select(FindUnresolved).FirstOrDefault(t => t is not null),
        _ => null,
    };

    /// <summary>
    /// その位置の、いちばん内側の式か宣言と、その名前の範囲。<c>?.</c> と <c>??</c> の上なら、左側の式。
    /// 宣言の範囲は本体を含むので、名前の範囲を分けて返す。
    /// </summary>
    static (SyntaxNode Node, TextSpan Name)? Target(SyntaxNode root, int position)
    {
        var token = root.FindToken(position);
        if (!token.Span.Contains(position))
        {
            // 識別子の直後（エディターのカーソルの位置）も受け付ける
            token = position > 0 ? root.FindToken(position - 1) : token;
            if (token.Span.End != position || !token.IsKind(SyntaxKind.IdentifierToken))
            {
                return null;
            }
        }
        switch (token.Parent)
        {
            case ConditionalAccessExpressionSyntax c when token == c.OperatorToken:
                return (c.Expression, c.Expression.Span);
            // `?.` の `.` は、右側の束縛に付く
            case MemberBindingExpressionSyntax m when token == m.OperatorToken:
                var left = m.Ancestors().OfType<ConditionalAccessExpressionSyntax>().First(c => c.WhenNotNull.Span.Contains(m.Span)).Expression;
                return (left, left.Span);
            case BinaryExpressionSyntax b when token == b.OperatorToken && b.IsKind(SyntaxKind.CoalesceExpression):
                return (b.Left, b.Left.Span);
            case AssignmentExpressionSyntax a when token == a.OperatorToken && a.IsKind(SyntaxKind.CoalesceAssignmentExpression):
                return (a.Left, a.Left.Span);
            case ExpressionSyntax e:
                return (e, e.Span);
            // 宣言の名前
            case { } d when token.IsKind(SyntaxKind.IdentifierToken) || token.IsKind(SyntaxKind.ThisKeyword):
                return (d, token.Span);
            default:
                return null;
        }
    }

    static ResolvedSymbol Describe(string root, Solution solution, ISymbol symbol)
    {
        // 拡張メソッドは、呼び出しの形（引数が 1 つ少ない）ではなく、宣言の形で返す
        var declared = symbol is IMethodSymbol { ReducedFrom: { } from } reduced
            ? (from.TypeParameters.Length > 0 ? from.Construct([.. reduced.TypeArguments]) : from)
            : symbol;
        var places = declared.OriginalDefinition.Locations
            .Where(l => l.IsInSource && l.SourceTree is not null)
            .Select(l => (Line: l.GetLineSpan().StartLinePosition, File: l.SourceTree!.FilePath))
            .Select(l => new SourcePlace(WorkspaceHost.RelativePath(root, l.File) ?? l.File.Replace('\\', '/'), l.Line.Line + 1, l.Line.Character + 1))
            .ToList();
        return new ResolvedSymbol(
            declared.ToDisplayString(s_type),
            declared is INamedTypeSymbol t ? t.TypeKind.ToString() : declared.Kind.ToString(),
            declared.ContainingType?.ToDisplayString(s_type),
            declared.ContainingAssembly?.Name,
            [.. places.Take(MaxLocations)],
            Math.Max(0, places.Count - MaxLocations));
    }
}
