using System.Diagnostics;
using System.Text.Json.Nodes;

namespace CSharpAgentTools.Worker.Tests;

/// <summary>
/// design-time build の途中でワーカーが終わっても、BuildHost とその子(リポジトリの target が動かすプロセス)を残さない。
/// ワーカーを別プロセスで起動し、止まる design-time build(<see cref="DotnetProbe.WriteHangingProject"/>)の途中で終わらせる。
/// </summary>
public class BuildHostExitTests
{
    [Fact]
    public async Task BuildHostEndsWhenTheInputOfTheWorkerCloses()
    {
        var exitCode = await AssertTheTargetEndsAfter(worker => worker.StandardInput.Close());
        // macOS では、後始末がプロセスグループの全員に SIGHUP を届かせると、グループのリーダーが落ちて 0 以外になる
        Assert.Equal(0, exitCode);
    }

    /// <summary>Rust は、時間内に終わらないワーカーを強制終了する。強制終了で後始末できるのは Windows だけ(Job Object)。</summary>
    [Fact]
    public async Task BuildHostEndsWhenTheWorkerIsKilledOnWindows()
    {
        if (!OperatingSystem.IsWindows())
        {
            return; // macOS には、親の強制終了で子を止める仕組みがない(docs/dotnet-plan.md)
        }
        await AssertTheTargetEndsAfter(worker => worker.Kill());
    }

    static async Task<int> AssertTheTargetEndsAfter(Action<Process> stop)
    {
        using var p = DotnetProbe.Create(restore: false);
        p.WriteHangingProject();
        using var worker = StartWorker();
        var init = new JsonObject
        {
            ["jsonrpc"] = "2.0",
            ["id"] = 1,
            ["method"] = "initialize",
            ["params"] = new JsonObject
            {
                ["root"] = p.Root,
                ["clientVersion"] = "test",
                ["kind"] = "dotnet",
                ["entries"] = new JsonArray(DotnetProbe.HangPath),
            },
        };
        await worker.StandardInput.WriteLineAsync(init.ToJsonString());
        await worker.StandardInput.FlushAsync();
        using var target = await WaitForTargetAsync(p.Full("Hang/pid"));

        stop(worker);
        // WaitForExitAsync は出力の終わりも待つが、出力のパイプは BuildHost も持っているので、HasExited を見る
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(30);
        while (!worker.HasExited && DateTime.UtcNow < deadline)
        {
            await Task.Delay(200);
        }
        Assert.True(worker.HasExited, "the worker did not end");

        deadline = DateTime.UtcNow + TimeSpan.FromSeconds(15);
        while (!target.HasExited && DateTime.UtcNow < deadline)
        {
            await Task.Delay(200);
        }
        Assert.True(target.HasExited, $"process {target.Id} started by the design-time build is still running after the worker ended");
        return worker.ExitCode;
    }

    /// <summary>
    /// macOS では、ワーカーを専用のプロセスグループに入れ、そのリーダー(perl)を返す。
    /// 後始末が誤ってグループ全体にシグナルを届かせたときに、テストの実行元や CI のランナーを巻き込まず、リーダーの終了コードで見つけるため。
    /// 見つけられるのは、launchd と同じセッションで動くとき(CI のランナーなど)だけである。端末から動かすと、誤りがあっても成功しうる。
    /// </summary>
    static Process StartWorker()
    {
        var start = new ProcessStartInfo(OperatingSystem.IsMacOS() ? "perl" : "dotnet")
        {
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        if (OperatingSystem.IsMacOS())
        {
            start.ArgumentList.Add("-e");
            start.ArgumentList.Add("setpgrp(0, 0); my $pid = fork; if (!$pid) { exec @ARGV; exit 127 } waitpid($pid, 0); exit($? ? 1 : 0)");
            start.ArgumentList.Add("dotnet");
        }
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(Path.Combine(AppContext.BaseDirectory, "csharp-agent-tools-worker.dll"));
        var worker = Process.Start(start)!;
        worker.OutputDataReceived += (_, _) => { };
        worker.ErrorDataReceived += (_, _) => { };
        worker.BeginOutputReadLine();
        worker.BeginErrorReadLine();
        return worker;
    }

    /// <summary>止まった target のプロセス(<c>pid</c> に書かれたもの)を待って開く。</summary>
    static async Task<Process> WaitForTargetAsync(string pidFile)
    {
        using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(120));
        while (true)
        {
            // 書き途中の数字を読まないように、改行まで書かれてから読む
            var text = File.Exists(pidFile) ? await ReadSharedAsync(pidFile) : "";
            if (text.EndsWith('\n') && int.TryParse(text.Trim(), out var pid))
            {
                var process = Process.GetProcessById(pid);
                _ = process.SafeHandle; // ハンドルを持っておく(PID が使い回されても、別のプロセスを見ない)
                return process;
            }
            await Task.Delay(200, cts.Token);
        }
    }

    static async Task<string> ReadSharedAsync(string path)
    {
        try
        {
            await using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var reader = new StreamReader(stream);
            return await reader.ReadToEndAsync();
        }
        catch (IOException)
        {
            return "";
        }
    }
}
