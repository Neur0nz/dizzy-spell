# Time listing a share several ways and print numbers only (no file or folder names):
#   .\probe.ps1 \\server\share\some\folder
# Copy it into target\release after `cargo build --release -p ingest --example netwalk` and
# `cargo build --release -p smbwalk --features lab`: it finds smbwalk.exe there and netwalk.exe in
# examples\ (or both next to it). Read-only: it lists folders and opens nothing
# else. Signs in as you; no password is asked or stored.
param([Parameter(Mandatory = $true)][string]$Unc, [int]$Runs = 2)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$parts = $Unc.TrimStart('\').Split('\', 3)
$server, $share = $parts[0], $parts[1]
$root = if ($parts.Count -gt 2) { $parts[2] } else { '' }
# Cargo puts examples in examples\ under target\release, next to smbwalk.exe.
$netwalk = @("$here\netwalk.exe", "$here\examples\netwalk.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $netwalk) { throw "netwalk.exe is neither next to probe.ps1 nor in examples\ below it" }

function Run($label, $exe, $argList, $envs) {
    foreach ($k in $envs.Keys) { Set-Item "env:$k" $envs[$k] }
    $out = [IO.Path]::GetTempFileName(); $errf = [IO.Path]::GetTempFileName()
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $exe -ArgumentList $argList -NoNewWindow -PassThru `
        -RedirectStandardOutput $out -RedirectStandardError $errf
    $peak = 0
    while (-not $p.HasExited) {
        try { $p.Refresh(); $peak = [Math]::Max($peak, $p.PeakWorkingSet64) } catch {}
        Start-Sleep -Milliseconds 100
    }
    $p.WaitForExit(); $sw.Stop()
    foreach ($k in $envs.Keys) { Remove-Item "env:$k" -ErrorAction SilentlyContinue }
    $line = (Get-Content $out | Select-Object -Last 1)
    $info = (Get-Content $errf | Where-Object { $_ -match '^dialect|error|panicked|sign in|walk:' } | Select-Object -First 2) -join ' | '
    $cpu = try { [Math]::Round($p.TotalProcessorTime.TotalSeconds, 2) } catch { '' }
    "{0}`t{1:N2}`t{2}`t{3:N1}`t{4}`t{5}`t{6}" -f $label, $sw.Elapsed.TotalSeconds, $cpu, ($peak / 1MB), $p.ExitCode, $line, $info
    Remove-Item $out, $errf
}

# Round trip as the time to open a TCP connection to port 445: company networks often drop
# ping, and PowerShell 5.1 and 7 name ping's time differently.
$rtts = foreach ($i in 1..10) {
    $c = [Net.Sockets.TcpClient]::new()
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try { $c.Connect($server, 445); $sw.Elapsed.TotalMilliseconds } catch {} finally { $c.Dispose() }
}
$rtt = if ($rtts) { ($rtts | Sort-Object)[[int][Math]::Floor(($rtts.Count - 1) / 2)] } else { 'no answer' }
"server round trip ms (TCP connect, median of 10)`t$rtt"
"label`twall_s`tcpu_s`tpeak_mb`texit`toutput`tinfo"
for ($i = 1; $i -le $Runs; $i++) {
    Run "windows-client" $netwalk @("`"$Unc`"") @{}
    Run "own-256" "$here\smbwalk.exe" @($server, 445, $share, '-', 'x', 256) @{ ROOT = $root }
    Run "own-1024" "$here\smbwalk.exe" @($server, 445, $share, '-', 'x', 1024) @{ ROOT = $root }
    # Several connections: a server with one process per connection (Samba) lists on more cores.
    Run "own-512-x4" "$here\smbwalk.exe" @($server, 445, $share, '-', 'x', 512) @{ ROOT = $root; CONNS = 4 }
    Run "own-1024-x8" "$here\smbwalk.exe" @($server, 445, $share, '-', 'x', 1024) @{ ROOT = $root; CONNS = 8 }
}
