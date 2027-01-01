$ErrorActionPreference='Continue'
$t="$env:RUNNER_TEMP\dz"; mkdir $t,$t\srv,$t\root,$t\srv\app,$t\srv\app\dizzy-spell-data | Out-Null
1..2000 | % { New-Item "$t\root\file$_.txt" | Out-Null }
$net=(Get-ChildItem target\debug -Recurse -Filter 'zz_net*.exe' | Select -First 1).FullName
Copy-Item $net $t\srv\app\net.exe
Copy-Item target\debug\dizzy.exe,target\debug\dizzy-spell.exe $t\srv\app
$db=& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -find '**\Hostx64\x64\dumpbin.exe' | Select -First 1
foreach($f in 'net','dizzy','dizzy-spell'){ "== $f"; & $db /headers "$t\srv\app\$f.exe" | Select-String 'Run from' }
function Share { New-SmbShare -Name dz -Path $t\srv -FullAccess Everyone | Out-Null }
Share
net use Z: \\localhost\dz
function Go($store){ $p=New-Object Diagnostics.Process; $i=$p.StartInfo; $i.FileName='Z:\app\net.exe'; $i.Arguments="$t\root $store run"; $i.RedirectStandardInput=$true; $i.RedirectStandardOutput=$true; $i.RedirectStandardError=$true; $i.UseShellExecute=$false; $p.Start()|Out-Null; $p }
"== choose a folder on Z:"
& Z:\app\net.exe $t\root $t\home\index choose Z:\kept
"== run, index moves to Z:"
$p=Go "$t\home\index"; sleep 4; $p.StandardInput.WriteLine('file1'); sleep 1
"== cut"
Remove-SmbShare -Name dz -Force; Get-SmbSession | Close-SmbSession -Force
New-Item $t\root\cut1.txt | Out-Null; $p.StandardInput.WriteLine('cut1'); sleep 20
$p.StandardInput.WriteLine('cut1'); New-Item $t\root\cut2.txt | Out-Null; sleep 3; $p.StandardInput.WriteLine('cut2'); $p.StandardInput.WriteLine('file7')
sleep 1; "alive: $(!$p.HasExited)"
"== back"; Share; sleep 2; New-Item $t\root\back3.txt | Out-Null; sleep 15; $p.StandardInput.WriteLine('back3'); sleep 1; $p.StandardInput.WriteLine('q')
$p.WaitForExit(60000); $p.StandardOutput.ReadToEnd(); $p.StandardError.ReadToEnd(); "exit $($p.ExitCode)"
Get-ChildItem $t\srv\kept -Recurse | % FullName
"== again"
$p=Go "$t\home\index"; sleep 3; $p.StandardInput.WriteLine('back3'); $p.StandardInput.WriteLine('cut'); $p.StandardInput.WriteLine('q'); $p.WaitForExit(60000); $p.StandardOutput.ReadToEnd()
"== portable window from Z:"
$before=Test-Path "$env:LOCALAPPDATA\dizzy-spell"; $before2=Test-Path "$env:APPDATA\dizzy-spell"
$env:HOME="$t\root"; $env:DIZZY_RENDERER='software'
$w=Start-Process Z:\app\dizzy-spell.exe -PassThru; sleep 25; "alive: $(!$w.HasExited)"
Get-ChildItem $t\srv\app\dizzy-spell-data -Recurse -File | % FullName
"profile folders before/after: $before $before2 $(Test-Path "$env:LOCALAPPDATA\dizzy-spell") $(Test-Path "$env:APPDATA\dizzy-spell")"
& Z:\app\dizzy.exe -n 3 file77
"== cut under the window"
Remove-SmbShare -Name dz -Force; Get-SmbSession | Close-SmbSession -Force; sleep 20; "alive: $(!$w.HasExited)"
Get-ChildItem $t\srv\app\dizzy-spell-data -Recurse -Filter crash* | % { Get-Content $_.FullName }
exit 0
