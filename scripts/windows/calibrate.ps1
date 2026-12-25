<#
.SYNOPSIS
    Measure a disk with DiskSpd the way the pager reads it, and write one JSON for the
    simulated device's presets (docs/perf/windows-calibration.md).

.DESCRIPTION
    Downloads nothing. It needs diskspd.exe 2.x from Microsoft's releases page,
    https://github.com/microsoft/diskspd/releases (DiskSpd.zip; the x64 build is in its
    amd64 folder), on PATH or given with -DiskSpd.

    It writes a test file of -SizeGB (default 4) of non-zero data in a new folder on -Drive,
    then runs, each for -Seconds (default 20) after -Warmup (default 5):
      - 4 KiB random reads, unbuffered (-Su: FILE_FLAG_NO_BUFFERING, as the pager opens its
        files), one thread per outstanding read (the pager's way: a blocking read per I/O
        worker), at 1, 4, 8, 16, 32 and 64 outstanding, with latency percentiles (-L);
      - the same with one thread and 4..64 outstanding (-t1 -o<n>), unless -SkipDepth;
      - 4 KiB sequential reads at QD1 (a stream page's time) and 1 MiB sequential reads at
        QD1 (bandwidth).
    About 6 minutes with the defaults. The test file is deleted at the end, also on failure
    or Ctrl+C. Close other programs that use the disk while it runs.

    Output: one JSON (-Out) with IOPS, MB/s and mean, p50, p90, p99, p99.9 and max latency
    per run, and the raw DiskSpd XML of every run in a folder beside it (<Out>.xml), which
    -ParseOnly turns into the JSON again. Then:
        python scripts\disk_calibrate.py <Out>
    prints the DISK_MODEL spec for the benchmarks.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\windows\calibrate.ps1 -Drive D: -DiskSpd C:\tools\diskspd\amd64\diskspd.exe

.EXAMPLE
    $env:DIZZY_MACHINE = 'win11-sata'; .\scripts\windows\calibrate.ps1 -Drive C: -Out calibrate-c.json

.EXAMPLE
    .\scripts\windows\calibrate.ps1 -ParseOnly calibrate-c.json.xml -Out calibrate-c.json
#>
[CmdletBinding()]
param(
    [string]$Drive = '',
    [string]$DiskSpd = '',
    [int]$SizeGB = 4,
    [int]$Seconds = 20,
    [int]$Warmup = 5,
    [string]$Out = '',
    [switch]$SkipDepth,
    [string]$ParseOnly = ''
)

$ErrorActionPreference = 'Stop'
$Inv = [System.Globalization.CultureInfo]::InvariantCulture
$Depths = @(1, 4, 8, 16, 32, 64)

function Find-DiskSpd([string]$Given) {
    if ($Given -ne '') {
        if (Test-Path -LiteralPath $Given -PathType Leaf) {
            return (Resolve-Path -LiteralPath $Given).Path
        }
        throw "no file at -DiskSpd $Given"
    }
    $cmd = Get-Command 'diskspd.exe' -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Path }
    throw ("diskspd.exe was not found on PATH. Download DiskSpd.zip (2.x) from " +
        "https://github.com/microsoft/diskspd/releases, unzip it, and pass " +
        "-DiskSpd <folder>\amd64\diskspd.exe or put that folder on PATH.")
}

function Machine-Id {
    if ($env:DIZZY_MACHINE) { return $env:DIZZY_MACHINE }
    # The same as scripts/bench_record.py: win-<cpus>c-<sha1 of the host name, 6 hex digits>.
    $sha = [System.Security.Cryptography.SHA1]::Create()
    $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes([System.Net.Dns]::GetHostName()))
    $hex = -join ($bytes | ForEach-Object { $_.ToString('x2') })
    return ('win-{0}c-{1}' -f [Environment]::ProcessorCount, $hex.Substring(0, 6))
}

function Num($Node, [string]$Path) {
    $n = $Node.SelectSingleNode($Path)
    if ($null -eq $n -or $n.InnerText -eq '') { return $null }
    return [double]::Parse($n.InnerText, $Inv)
}

function Us($Ms) {
    if ($null -eq $Ms) { return $null }
    return [math]::Round($Ms * 1000.0, 1)
}

# One DiskSpd XML result as the numbers the device model needs.
function Convert-Result([xml]$Xml, [string]$Name, [string]$Form, [int]$Threads, [int]$Outstanding, [int]$Block) {
    $ts = $Xml.SelectSingleNode('/Results/TimeSpan')
    if ($null -eq $ts) { throw "$Name : no /Results/TimeSpan in DiskSpd's XML" }
    $secs = Num $ts 'TestTimeSeconds'
    $reads = 0.0
    $bytes = 0.0
    foreach ($t in $ts.SelectNodes('Thread/Target')) {
        $reads += Num $t 'ReadCount'
        $bytes += Num $t 'ReadBytes'
    }
    $r = [ordered]@{
        name = $Name; form = $Form; threads = $Threads; outstanding = $Outstanding
        qd = $Threads * $Outstanding; block = $Block; seconds = $secs; reads = $reads
        iops = [math]::Round($reads / $secs, 1)
        mbps = [math]::Round($bytes / $secs / 1e6, 1)
        mean_us = Us (Num $ts 'Latency/AverageReadMilliseconds')
        p50_us = $null; p90_us = $null; p99_us = $null; p999_us = $null; max_us = $null
    }
    foreach ($b in $ts.SelectNodes('Latency/Bucket')) {
        $p = $b.SelectSingleNode('Percentile')
        if ($null -eq $p) { continue }
        $v = Us (Num $b 'ReadMilliseconds')
        switch ($p.InnerText) {
            '50' { $r.p50_us = $v }
            '90' { $r.p90_us = $v }
            '99' { $r.p99_us = $v }
            '99.9' { $r.p999_us = $v }
            '100' { $r.max_us = $v }
        }
    }
    return $r
}

# The runs, in order: name, form, threads, outstanding, block, DiskSpd's pattern flags.
function Plan {
    $p = @()
    foreach ($q in $Depths) { $p += , @("rand4k-t$q-o1", 'threads', $q, 1, 4096, '-r') }
    if (-not $SkipDepth) {
        foreach ($q in $Depths) {
            if ($q -gt 1) { $p += , @("rand4k-t1-o$q", 'depth', 1, $q, 4096, '-r') }
        }
    }
    $p += , @('seq4k-t1-o1', 'seq', 1, 1, 4096, '-s')
    $p += , @('seq1m-t1-o1', 'seq', 1, 1, 1048576, '-s')
    return $p
}

function Build-Json([string]$XmlDir, $Meta) {
    $rand = @()
    $seq4k = $null
    $seq1m = $null
    $version = ''
    foreach ($run in Plan) {
        $path = Join-Path $XmlDir ($run[0] + '.xml')
        if (-not (Test-Path -LiteralPath $path)) { continue }
        [xml]$x = Get-Content -LiteralPath $path -Raw
        $v = $x.SelectSingleNode('/Results/System/Tool/Version')
        if ($v) { $version = $v.InnerText }
        $r = Convert-Result $x $run[0] $run[1] $run[2] $run[3] $run[4]
        if ($run[0] -eq 'seq4k-t1-o1') { $seq4k = $r }
        elseif ($run[0] -eq 'seq1m-t1-o1') { $seq1m = $r }
        else { $rand += , $r }
    }
    $Meta.diskspd_version = $version
    $Meta.random_4k = $rand
    $Meta.seq_4k = $seq4k
    $Meta.seq_1m = $seq1m
    return $Meta
}

function Write-Json($Obj, [string]$Path) {
    $json = $Obj | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText($Path, $json, (New-Object System.Text.UTF8Encoding($false)))
}

function Show-Summary($Res) {
    '{0,-14} {1,10} {2,9} {3,9} {4,9} {5,9}' -f 'run', 'IOPS', 'MB/s', 'mean us', 'p50 us', 'p99 us'
    foreach ($r in @($Res.random_4k) + @($Res.seq_4k, $Res.seq_1m)) {
        if ($null -eq $r) { continue }
        '{0,-14} {1,10:N0} {2,9:N1} {3,9:N1} {4,9:N1} {5,9:N1}' -f $r.name, $r.iops, $r.mbps, $r.mean_us, $r.p50_us, $r.p99_us
    }
}

if ($ParseOnly -ne '') {
    if ($Out -eq '') { throw '-ParseOnly needs -Out <file.json>' }
    $metaPath = Join-Path $ParseOnly 'meta.json'
    $meta = [ordered]@{}
    if (Test-Path -LiteralPath $metaPath) {
        $m = Get-Content -LiteralPath $metaPath -Raw | ConvertFrom-Json
        foreach ($p in $m.PSObject.Properties) { $meta[$p.Name] = $p.Value }
    }
    $res = Build-Json $ParseOnly $meta
    Write-Json $res $Out
    Show-Summary $res
    "wrote $Out"
    return
}

$exe = Find-DiskSpd $DiskSpd
if ($Drive -eq '') { $Drive = Split-Path -Qualifier $env:TEMP }
$Drive = $Drive.TrimEnd('\')
if ($Drive -notmatch '^[A-Za-z]:$') { throw "-Drive $Drive : give a drive letter such as D:" }
$machine = Machine-Id
$stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
if ($Out -eq '') { $Out = "calibrate-$machine-$($Drive.Substring(0, 1))-$stamp.json" }
if (-not [System.IO.Path]::IsPathRooted($Out)) { $Out = Join-Path (Get-Location).Path $Out }
$Out = [System.IO.Path]::GetFullPath($Out)
$xmlDir = "$Out.xml"
New-Item -ItemType Directory -Force -Path $xmlDir | Out-Null

$free = (Get-PSDrive -Name $Drive.Substring(0, 1)).Free
$size = [int64]$SizeGB * 1GB
if ($free -lt $size + 1GB) {
    throw ("{0} has {1:N1} GB free; the test file needs {2} GB and 1 GB to spare (-SizeGB)" -f $Drive, ($free / 1GB), $SizeGB)
}

$disk = [ordered]@{ model = ''; bus = ''; media = '' }
try {
    $part = Get-Partition -DriveLetter $Drive.Substring(0, 1) -ErrorAction Stop
    $d = Get-Disk -Number $part.DiskNumber -ErrorAction Stop
    $disk.model = [string]$d.FriendlyName
    $disk.bus = [string]$d.BusType
    $pd = Get-PhysicalDisk -ErrorAction Stop | Where-Object { [string]$_.DeviceId -eq [string]$part.DiskNumber } | Select-Object -First 1
    if ($pd) { $disk.media = [string]$pd.MediaType }
} catch {
    Write-Warning "could not read the disk's model: $($_.Exception.Message)"
}

$meta = [ordered]@{
    schema = 1
    tool = 'diskspd'
    diskspd = $exe
    utc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    machine = $machine
    os = [Environment]::OSVersion.VersionString
    cpus = [Environment]::ProcessorCount
    drive = $Drive
    disk = $disk
    file_bytes = $size
    seconds = $Seconds
    warmup = $Warmup
    flags = "-w0 -Su -L -n -d$Seconds -W$Warmup"
}
Write-Json $meta (Join-Path $xmlDir 'meta.json')

$dir = Join-Path "$Drive\" ('dizzy-calibrate-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$file = Join-Path $dir 'test.dat'
try {
    New-Item -ItemType Directory -Path $dir | Out-Null
    Write-Host ("writing a {0} GB test file at {1}" -f $SizeGB, $file)
    # Written through the file cache, then flushed to the disk: data in every block, so the
    # SSD reads real pages (a file DiskSpd creates with -c may be left unwritten).
    $buf = New-Object byte[] (1MB)
    (New-Object System.Random 20261205).NextBytes($buf)
    $fs = [System.IO.File]::Open($file, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
    try {
        for ($i = 0; $i -lt $SizeGB * 1024; $i++) {
            [System.BitConverter]::GetBytes([int64]$i).CopyTo($buf, 0)
            $fs.Write($buf, 0, $buf.Length)
        }
        $fs.Flush($true)
    } finally {
        $fs.Dispose()
    }

    $runs = Plan
    $k = 0
    foreach ($run in $runs) {
        $k++
        $name, $form, $t, $o, $b, $pattern = $run
        $xmlPath = Join-Path $xmlDir "$name.xml"
        $errPath = Join-Path $xmlDir "$name.err.txt"
        $argLine = "-b$b $pattern -w0 -Su -L -n -t$t -o$o -d$Seconds -W$Warmup -Rxml `"$file`""
        Write-Host ("[{0}/{1}] diskspd {2}" -f $k, $runs.Count, $argLine)
        $p = Start-Process -FilePath $exe -ArgumentList $argLine -NoNewWindow -Wait -PassThru `
            -RedirectStandardOutput $xmlPath -RedirectStandardError $errPath
        if ($p.ExitCode -ne 0) {
            throw ("diskspd exited with {0} on {1}; see {2}" -f $p.ExitCode, $name, $errPath)
        }
        if ((Get-Item -LiteralPath $errPath).Length -eq 0) { Remove-Item -LiteralPath $errPath }
    }
} finally {
    if (Test-Path -LiteralPath $dir) {
        try {
            Remove-Item -LiteralPath $dir -Recurse -Force
            Write-Host "deleted $dir"
        } catch {
            # After Ctrl+C a diskspd.exe may still hold the file for its last seconds.
            Write-Warning "could not delete $dir ($($_.Exception.Message)); delete it once diskspd.exe has ended"
        }
    }
}

$res = Build-Json $xmlDir $meta
Write-Json $res $Out
Show-Summary $res
"wrote $Out (raw DiskSpd XML in $xmlDir)"
"next: python scripts\disk_calibrate.py `"$Out`""
