﻿<#
.SYNOPSIS
    CamDeck vs 原版创米 Windows 客户端 性能与资源实测对比工具（v2 精确口径版，零依赖）
.DESCRIPTION
    修复说明：
    1. 先预热 GPU 计数器并丢弃第 1 个冷启动样本，且 CPU 时间戳与 Get-Process 同一时刻采样，
       杜绝首次调用 Get-Counter 耗时导致的 CPU 峰值虚高。
    2. GPU 占用按 Windows 任务管理器口径（同进程各引擎取 Max），同时额外分列 3D / VideoDecode。
    3. 实测进程架构（IsWow64Process：32-bit WOW64 vs 64-bit 原生）。
#>
param(
    [int]$Seconds = 20,
    [string]$CamDeckFilter = "",
    [string]$ImiFilter = ""
)

$ErrorActionPreference = "SilentlyContinue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class WinArchHelper {
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern IntPtr OpenProcess(uint access, bool inherit, int pid);

    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool CloseHandle(IntPtr h);

    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool IsWow64Process(IntPtr hProcess, out bool wow64);

    public static string GetProcessBitness(int pid) {
        IntPtr h = OpenProcess(0x1000, false, pid);
        if (h == IntPtr.Zero) return "unknown";
        try {
            bool isWow64 = false;
            if (IsWow64Process(h, out isWow64)) {
                return isWow64 ? "32-bit (WOW64)" : "64-bit";
            }
            return "unknown";
        } finally {
            CloseHandle(h);
        }
    }
}
"@

function Get-HostSummary {
    $os = Get-CimInstance Win32_OperatingSystem
    $cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name.Trim()
    $gpus = (Get-CimInstance Win32_VideoController | ForEach-Object { $_.Name.Trim() }) -join " / "
    $ramGb = [math]::Round(($os.TotalVisibleMemorySize / 1MB), 1)
    $cores = [Environment]::ProcessorCount
    return [ordered]@{
        os = "$($os.Caption.Trim()) ($($os.Version))"
        cpu = $cpu
        logical_cores = $cores
        gpu = $gpus
        ram_gb = $ramGb
        timestamp = (Get-Date -Format "yyyy-MM-dd HH:mm:ss")
    }
}

function Find-CamDeckPids {
    param([string]$ExtraFilter)
    $all = Get-CimInstance Win32_Process
    $matched = @()
    foreach ($p in $all) {
        $name = "$($p.Name)".ToLower()
        $cmd = "$($p.CommandLine)".ToLower()
        $hit = $false
        if ($ExtraFilter -and ($name -like "*$($ExtraFilter.ToLower())*" -or $cmd -like "*$($ExtraFilter.ToLower())*")) {
            $hit = $true
        } elseif ($name -like "camdeck*" -or $name -like "go2rtc*") {
            $hit = $true
        } elseif ($name -like "python*" -and ($cmd -like "*desktop_app.py*" -or $cmd -like "*camdeck*")) {
            $hit = $true
        }
        if ($hit) { $matched += [int]$p.ProcessId }
    }
    return ($matched | Sort-Object -Unique)
}

function Find-ImiPids {
    param([string]$ExtraFilter, [int[]]$ExcludePids)
    $all = Get-CimInstance Win32_Process
    $matched = @()
    $keywords = @("imicamera", "imi camera", "imilab", "imipc", "chuangmi", "xiaobai", "micamera", "mihome")
    foreach ($p in $all) {
        $pidInt = [int]$p.ProcessId
        if ($ExcludePids -contains $pidInt) { continue }
        $name = "$($p.Name)".ToLower()
        $cmd = "$($p.CommandLine)".ToLower()
        $hit = $false
        if ($ExtraFilter) {
            if ($name -like "*$($ExtraFilter.ToLower())*" -or $cmd -like "*$($ExtraFilter.ToLower())*") { $hit = $true }
        } else {
            foreach ($kw in $keywords) {
                if ($name -like "*$kw*" -or $cmd -like "*$kw*") {
                    if ($cmd -like "*imicamera-viewer*") { continue }
                    $hit = $true
                    break
                }
            }
        }
        if ($hit) { $matched += $pidInt }
    }
    return ($matched | Sort-Object -Unique)
}

function Prompt-SelectGroup {
    param([string]$Label, [int[]]$ExcludePids)
    Write-Host ""
    Write-Host "未自动识别到 [$Label] 进程。当前带窗口的进程列表：" -ForegroundColor Yellow
    $guiProcs = Get-Process | Where-Object {
        $_.MainWindowTitle -ne "" -and ($ExcludePids -notcontains $_.Id)
    } | Sort-Object WorkingSet64 -Descending | Select-Object -First 20

    $idx = 1
    $map = @{}
    foreach ($gp in $guiProcs) {
        $bit = [WinArchHelper]::GetProcessBitness($gp.Id)
        $memMb = [math]::Round($gp.WorkingSet64 / 1MB, 1)
        Write-Host ("  [{0,2}] PID={1,-6} {2,-22} {3,-15} {4,6} MB  标题: {5}" -f $idx, $gp.Id, $gp.ProcessName, $bit, $memMb, $gp.MainWindowTitle)
        $map[$idx] = $gp.ProcessName
        $idx++
    }
    Write-Host ""
    $ans = Read-Host "请输入 [$Label] 对应的编号、进程名关键字（或直接回车跳过该组）"
    if ([string]::IsNullOrWhiteSpace($ans)) { return @() }
    $num = 0
    if ([int]::TryParse($ans.Trim(), [ref]$num) -and $map.ContainsKey($num)) {
        $pname = $map[$num]
        return @(Get-Process -Name $pname -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    }
    $kw = $ans.Trim().ToLower()
    $res = @()
    foreach ($p in (Get-CimInstance Win32_Process)) {
        if (("$($p.Name)".ToLower() -like "*$kw*") -or ("$($p.CommandLine)".ToLower() -like "*$kw*")) {
            $res += [int]$p.ProcessId
        }
    }
    return ($res | Sort-Object -Unique)
}

function Expand-ChildPids {
    param([int[]]$RootPids)
    if (-not $RootPids -or $RootPids.Count -eq 0) { return @() }
    $all = Get-CimInstance Win32_Process
    $set = New-Object 'System.Collections.Generic.HashSet[int]'
    foreach ($r in $RootPids) { [void]$set.Add($r) }
    $changed = $true
    while ($changed) {
        $changed = $false
        foreach ($p in $all) {
            $pp = [int]$p.ParentProcessId
            $id = [int]$p.ProcessId
            if ($set.Contains($pp) -and -not $set.Contains($id)) {
                [void]$set.Add($id)
                $changed = $true
            }
        }
    }
    return @($set | Sort-Object)
}

function Get-GpuDetailByPid {
    # Returns map[pid] = @{ max=TaskMgrLikeMax, d3d=3D, dec=VideoDecode, luid=activeAdapterLuid }
    $byPid = @{}
    try {
        $samples = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction Stop).CounterSamples
        foreach ($s in $samples) {
            $val = [double]$s.CookedValue
            if ($val -le 0.0) { continue }
            if ($s.InstanceName -match 'pid_(\d+)_luid_(0x[0-9a-fA-F]+_0x[0-9a-fA-F]+).*engtype_([A-Za-z0-9_]+)') {
                $p = [int]$Matches[1]
                $luid = $Matches[2]
                $eng = $Matches[3]
                if (-not $byPid.ContainsKey($p)) {
                    $byPid[$p] = @{ max = 0.0; d3d = 0.0; dec = 0.0; luids = (New-Object 'System.Collections.Generic.HashSet[string]') }
                }
                [void]$byPid[$p].luids.Add($luid)
                if ($val -gt $byPid[$p].max) { $byPid[$p].max = $val }
                if ($eng -eq "3D") { $byPid[$p].d3d += $val }
                elseif ($eng -like "VideoDecode*") { $byPid[$p].dec += $val }
            }
        }
    } catch {
        # GPU counter unavailable
    }
    return $byPid
}

function Describe-Group {
    param([string]$Title, [int[]]$Pids)
    Write-Host "[$Title]" -ForegroundColor Cyan
    if (-not $Pids -or $Pids.Count -eq 0) {
        Write-Host "  (未检测到进程)" -ForegroundColor DarkGray
        return @()
    }
    $meta = @()
    foreach ($id in $Pids) {
        $proc = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($null -eq $proc) { continue }
        $bit = [WinArchHelper]::GetProcessBitness($id)
        $ws = [math]::Round($proc.WorkingSet64 / 1MB, 1)
        $pm = [math]::Round($proc.PrivateMemorySize64 / 1MB, 1)
        Write-Host ("  PID={0,-6} {1,-22} 架构={2,-15} 专用内存={3,6} MB  物理工作集={4,6} MB" -f $id, $proc.ProcessName, $bit, $pm, $ws)
        $meta += [ordered]@{ pid = $id; name = $proc.ProcessName; bitness = $bit }
    }
    return $meta
}

function Calc-Stats {
    param([double[]]$Arr)
    if (-not $Arr -or $Arr.Count -eq 0) {
        return [ordered]@{ avg = 0.0; max = 0.0; min = 0.0 }
    }
    $m = $Arr | Measure-Object -Average -Maximum -Minimum
    return [ordered]@{
        avg = [math]::Round($m.Average, 2)
        max = [math]::Round($m.Maximum, 2)
        min = [math]::Round($m.Minimum, 2)
    }
}

Write-Host "================================================================" -ForegroundColor Green
Write-Host "  CamDeck vs 原版创米 Windows 性能实测工具 (v2 精确口径版)" -ForegroundColor Green
Write-Host "================================================================" -ForegroundColor Green
Write-Host "提示：请确认两边已稳定播放【相同路数、相同清晰度】至少 5 秒，且都处于可见状态。" -ForegroundColor Gray
Write-Host ""

$hostInfo = Get-HostSummary
Write-Host "测试机器信息：" -ForegroundColor White
Write-Host "  系统 : $($hostInfo.os)"
Write-Host "  CPU  : $($hostInfo.cpu) ($($hostInfo.logical_cores) 逻辑核心)"
Write-Host "  GPU  : $($hostInfo.gpu)"
Write-Host "  内存 : $($hostInfo.ram_gb) GB"
Write-Host ""

$camPids = Expand-ChildPids (Find-CamDeckPids -ExtraFilter $CamDeckFilter)
if ($camPids.Count -eq 0) {
    $camPids = Expand-ChildPids (Prompt-SelectGroup -Label "CamDeck" -ExcludePids @())
}
$imiPids = Expand-ChildPids (Find-ImiPids -ExtraFilter $ImiFilter -ExcludePids $camPids)
if ($imiPids.Count -eq 0) {
    $imiPids = Expand-ChildPids (Prompt-SelectGroup -Label "原版创米客户端" -ExcludePids $camPids)
}

Write-Host ""
$camMeta = Describe-Group -Title "CamDeck 进程组（含内置 go2rtc）" -Pids $camPids
$imiMeta = Describe-Group -Title "原版创米 Windows 客户端进程组" -Pids $imiPids

if ($camPids.Count -eq 0 -and $imiPids.Count -eq 0) {
    Write-Host "未选中任何待测进程，退出。" -ForegroundColor Red
    exit 1
}

Write-Host ""
Write-Host "正在预热 Windows 性能计数器（不计入结果）..." -ForegroundColor DarkYellow
$null = Get-GpuDetailByPid

$cores = [double]$hostInfo.logical_cores
$groups = [ordered]@{
    camdeck = @{ pids = $camPids; meta = $camMeta; cpu = @(); gpuMax = @(); gpu3d = @(); gpuDec = @(); luids = (New-Object 'System.Collections.Generic.HashSet[string]'); priv = @(); ws = @(); th = @(); hnd = @(); prevCpu = @{} }
    imicamera = @{ pids = $imiPids; meta = $imiMeta; cpu = @(); gpuMax = @(); gpu3d = @(); gpuDec = @(); luids = (New-Object 'System.Collections.Generic.HashSet[string]'); priv = @(); ws = @(); th = @(); hnd = @(); prevCpu = @{} }
}

# Capture clean baseline right AFTER warmup!
$prevWall = [DateTime]::UtcNow
foreach ($gk in @("camdeck", "imicamera")) {
    foreach ($id in $groups[$gk].pids) {
        $p = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($p) { $groups[$gk].prevCpu[$id] = $p.TotalProcessorTime.TotalSeconds }
    }
}

Write-Host "开始连续采样 $Seconds 轮（精确同刻对齐时间戳，已剔除预热）..." -ForegroundColor Yellow

for ($i = 1; $i -le $Seconds; $i++) {
    Start-Sleep -Milliseconds 1000
    # Query GPU counter FIRST, then read wall clock & process CPU at the EXACT same instant!
    $gpuMap = Get-GpuDetailByPid
    $nowWall = [DateTime]::UtcNow
    $dt = [math]::Max(0.2, ($nowWall - $prevWall).TotalSeconds)
    $prevWall = $nowWall

    foreach ($gk in @("camdeck", "imicamera")) {
        $g = $groups[$gk]
        if ($g.pids.Count -eq 0) { continue }
        $sumCpu = 0.0; $maxGpu = 0.0; $sum3d = 0.0; $sumDec = 0.0
        $sumPriv = 0.0; $sumWs = 0.0; $sumTh = 0; $sumHnd = 0
        foreach ($id in $g.pids) {
            $p = Get-Process -Id $id -ErrorAction SilentlyContinue
            if (-not $p) { continue }
            $curCpu = $p.TotalProcessorTime.TotalSeconds
            if ($g.prevCpu.ContainsKey($id)) {
                $dCpu = [math]::Max(0.0, $curCpu - $g.prevCpu[$id])
                $pct = ($dCpu / ($dt * $cores)) * 100.0
                $sumCpu += [math]::Min(100.0, $pct)
            }
            $g.prevCpu[$id] = $curCpu
            if ($gpuMap.ContainsKey($id)) {
                if ($gpuMap[$id].max -gt $maxGpu) { $maxGpu = $gpuMap[$id].max }
                $sum3d += $gpuMap[$id].d3d
                $sumDec += $gpuMap[$id].dec
                foreach ($lu in $gpuMap[$id].luids) { [void]$g.luids.Add($lu) }
            }
            $sumPriv += ($p.PrivateMemorySize64 / 1MB)
            $sumWs += ($p.WorkingSet64 / 1MB)
            $sumTh += $p.Threads.Count
            $sumHnd += $p.HandleCount
        }
        $g.cpu += [math]::Min(100.0, $sumCpu)
        $g.gpuMax += $maxGpu
        $g.gpu3d += $sum3d
        $g.gpuDec += $sumDec
        $g.priv += $sumPriv
        $g.ws += $sumWs
        $g.th += [double]$sumTh
        $g.hnd += [double]$sumHnd
    }
    $cCpuStr = if ($groups.camdeck.cpu.Count -gt 0) { "{0:F1}% / GPU {1:F1}%" -f $groups.camdeck.cpu[-1], $groups.camdeck.gpuMax[-1] } else { "-" }
    $iCpuStr = if ($groups.imicamera.cpu.Count -gt 0) { "{0:F1}% / GPU {1:F1}%" -f $groups.imicamera.cpu[-1], $groups.imicamera.gpuMax[-1] } else { "-" }
    Write-Host ("  [{0,2}/{1}] (dt={2:F2}s) CamDeck: {3,-18} | 创米: {4}" -f $i, $Seconds, $dt, $cCpuStr, $iCpuStr)
}

function Build-Summary {
    param($g)
    return [ordered]@{
        process_count = $g.pids.Count
        processes = $g.meta
        gpu_luids = @($g.luids | Sort-Object)
        cpu_pct = Calc-Stats $g.cpu
        gpu_taskmgr_pct = Calc-Stats $g.gpuMax
        gpu_3d_pct = Calc-Stats $g.gpu3d
        gpu_decode_pct = Calc-Stats $g.gpuDec
        private_mem_mb = Calc-Stats $g.priv
        working_set_mb = Calc-Stats $g.ws
        threads = Calc-Stats $g.th
        handles = Calc-Stats $g.hnd
    }
}

$camSum = Build-Summary $groups.camdeck
$imiSum = Build-Summary $groups.imicamera

$report = [ordered]@{
    tool_version = "v2_aligned_clock_taskmgr_gpu"
    host = $hostInfo
    sample_rounds = $Seconds
    camdeck = $camSum
    imicamera = $imiSum
}

$lines = @()
$lines += ""
$lines += "==================== Windows 实测对比结果 (v2 精确口径, $Seconds 轮) ===================="
$lines += "系统: $($hostInfo.os)"
$lines += "硬件: $($hostInfo.cpu) | GPU: $($hostInfo.gpu) | 内存: $($hostInfo.ram_gb) GB"
$lines += "时间: $($hostInfo.timestamp)"
$lines += ""
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "指标", "CamDeck (含 go2rtc)", "原版创米 Windows 客户端")
$lines += ("-" * 82)

$camArch = ($camMeta | ForEach-Object { $_.bitness } | Sort-Object -Unique) -join ", "
$imiArch = ($imiMeta | ForEach-Object { $_.bitness } | Sort-Object -Unique) -join ", "
if (-not $camArch) { $camArch = "未测" }
if (-not $imiArch) { $imiArch = "未测" }

$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "进程架构", $camArch, $imiArch)
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "GPU 适配器 LUID", (($camSum.gpu_luids) -join ","), (($imiSum.gpu_luids) -join ","))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "CPU 占用 (%)", ("均值 {0:F2}% / 峰值 {1:F2}%" -f $camSum.cpu_pct.avg, $camSum.cpu_pct.max), ("均值 {0:F2}% / 峰值 {1:F2}%" -f $imiSum.cpu_pct.avg, $imiSum.cpu_pct.max))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "GPU 任务管理器 (%)", ("均值 {0:F2}% / 峰值 {1:F2}%" -f $camSum.gpu_taskmgr_pct.avg, $camSum.gpu_taskmgr_pct.max), ("均值 {0:F2}% / 峰值 {1:F2}%" -f $imiSum.gpu_taskmgr_pct.avg, $imiSum.gpu_taskmgr_pct.max))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "  ├ GPU 3D (%)", ("均值 {0:F2}%" -f $camSum.gpu_3d_pct.avg), ("均值 {0:F2}%" -f $imiSum.gpu_3d_pct.avg))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "  └ GPU 硬解 (%)", ("均值 {0:F2}%" -f $camSum.gpu_decode_pct.avg), ("均值 {0:F2}%" -f $imiSum.gpu_decode_pct.avg))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "专用内存 (MB)", ("均值 {0:F1} / 峰值 {1:F1}" -f $camSum.private_mem_mb.avg, $camSum.private_mem_mb.max), ("均值 {0:F1} / 峰值 {1:F1}" -f $imiSum.private_mem_mb.avg, $imiSum.private_mem_mb.max))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "物理工作集 (MB)", ("均值 {0:F1} / 峰值 {1:F1}" -f $camSum.working_set_mb.avg, $camSum.working_set_mb.max), ("均值 {0:F1} / 峰值 {1:F1}" -f $imiSum.working_set_mb.avg, $imiSum.working_set_mb.max))
$lines += ("{0,-20} | {1,-28} | {2,-28}" -f "线程 / 句柄", ("{0:F0} / {1:F0}" -f $camSum.threads.avg, $camSum.handles.avg), ("{0:F0} / {1:F0}" -f $imiSum.threads.avg, $imiSum.handles.avg))
$lines += "=================================================================================="

$summaryText = $lines -join "`r`n"
Write-Host $summaryText -ForegroundColor White

$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$outDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$txtPath = Join-Path $outDir "bench_win_result_v2_$stamp.txt"
$jsonPath = Join-Path $outDir "bench_win_result_v2_$stamp.json"

[System.IO.File]::WriteAllText($txtPath, $summaryText, (New-Object System.Text.UTF8Encoding($true)))
[System.IO.File]::WriteAllText($jsonPath, ($report | ConvertTo-Json -Depth 6), (New-Object System.Text.UTF8Encoding($true)))

Write-Host ""
Write-Host "已保存 v2 精确报告：" -ForegroundColor Green
Write-Host "  TXT : $txtPath"
Write-Host "  JSON: $jsonPath"
