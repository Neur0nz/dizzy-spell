# Install a release's Setup.exe on this machine, use it once, and take it out again. For a machine
# that is thrown away, such as the release workflow's: it changes the user's PATH and autostart.
#
#   try-install.ps1 DizzySpell-win-Setup.exe 0.5.0
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'

function Need($what, $ok) {
    if (-not $ok) { throw "not so: $what" }
    Write-Host "ok: $what"
}
function Wait-For($what, $seconds, [scriptblock]$test) {
    for ($i = 0; $i -lt $seconds; $i++) {
        if (& $test) { Write-Host "ok: $what (after $i s)"; return }
        Start-Sleep 1
    }
    throw "not within $seconds s: $what"
}
function UserPath { (Get-Item HKCU:\Environment).GetValue('Path', '', 'DoNotExpandEnvironmentNames') }
function Autostart { (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run).'Dizzy Spell' }

$app = Join-Path $env:LOCALAPPDATA 'DizzySpell'
$bin = Join-Path $app 'current'
$data = Join-Path $env:LOCALAPPDATA 'dizzy-spell'

$p = Start-Process $Setup -ArgumentList '--silent' -PassThru -Wait
Need 'the installer ends well' ($p.ExitCode -eq 0)
Wait-For 'the programs are there' 30 { (Test-Path "$bin\dizzy-spell.exe") -and (Test-Path "$bin\dizzy.exe") }
# This machine may have Microsoft's C++ runtime where a fresh Windows does not (.cargo/config.toml).
foreach ($exe in 'dizzy-spell.exe', 'dizzy.exe') {
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes("$bin\$exe"))
    $dlls = [regex]::Matches($text, '(?i)(vcruntime|msvcp)\d+\w*\.dll').Value | Sort-Object -Unique
    Need "$exe needs no C++ runtime installed (it names: $dlls)" (-not $dlls)
}
$said = & "$bin\dizzy.exe" --version
Need "dizzy says $Version (it says '$said')" ($said -eq "dizzy $Version")
Need 'its folder is on the PATH' ((UserPath).Split(';') -contains $bin)
Need 'it starts with Windows' ((Autostart) -like "*$bin*")
Need 'it is in the Start menu' (Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Dizzy Spell.lnk")

# The window reads the home folder and saves its index; then `dizzy` answers from that.
$file = Join-Path $HOME 'Documents\quarterly otter report.txt'
New-Item -ItemType File -Force $file | Out-Null
if (-not (Get-Process dizzy-spell -ErrorAction Ignore)) { Start-Process "$bin\dizzy-spell.exe" }
Wait-For 'the index is saved' 300 { Test-Path "$data\index\*" }
Wait-For 'dizzy finds a file' 60 { (& "$bin\dizzy.exe" quarterly otter) -contains $file }
Need 'the window still runs' (Get-Process dizzy-spell -ErrorAction Ignore)
if (Test-Path "$data\crash.log") { Get-Content "$data\crash.log"; throw 'it wrote a crash log' }
Stop-Process -Name dizzy-spell -Force

$entry = Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\DizzySpell
Need "Windows lists version $($entry.DisplayVersion)" ($entry.DisplayVersion)
Start-Process (Join-Path $app 'Update.exe') -ArgumentList '--uninstall', '--silent' -Wait
Wait-For 'the programs are gone' 30 { -not (Test-Path "$bin\dizzy-spell.exe") }
Need 'its folder is off the PATH' (-not ((UserPath).Split(';') -contains $bin))
Need 'it no longer starts with Windows' (-not (Autostart))
Write-Host "$Setup`: installs, finds a file, and goes again"
