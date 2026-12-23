# Installs Cay, starts it, and uninstalls it, checking each step. For a throwaway machine such as a CI
# runner: it installs for the current user and at the end deletes Cay's data.
#   tools\installer\check.ps1 -Setup <cay-...-setup.exe>
param([Parameter(Mandatory)] [string] $Setup)
$ErrorActionPreference = 'Stop'

$app = "$env:LOCALAPPDATA\Programs\Cay"
$data = "$env:LOCALAPPDATA\Cay"
$link = "$([Environment]::GetFolderPath('Programs'))\Cay.lnk"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

function Assert($what, $ok) {
    if (-not $ok) { throw "FAILED: $what" }
    Write-Host "ok: $what"
}
function Start-Silent($exe, $more) {
    $p = Start-Process $exe -ArgumentList (@('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') + $more) -PassThru -Wait
    $p.ExitCode
}
function Uninstall($more) {
    $code = Start-Silent "$app\unins000.exe" $more
    # The uninstaller finishes from a copy of itself.
    for ($i = 0; $i -lt 60 -and (Test-Path $app); $i++) { Start-Sleep -Milliseconds 500 }
    $code
}

Assert 'Cay is not here yet' (-not (Test-Path $app) -and -not (Test-Path $data))
Assert 'it installs' ((Start-Silent $Setup @()) -eq 0)
foreach ($f in 'cay.exe', 'cay-stt.exe', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'LICENSE',
    'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_LICENCES.txt') {
    Assert "$f is installed" (Test-Path "$app\$f")
}
Assert 'it is in the Start menu' (Test-Path $link)
$size = (Get-ChildItem $app -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ('installed size: {0:N1} MB' -f ($size / 1e6))

$cay = Start-Process "$app\cay.exe" -PassThru
Start-Sleep 15
$cay.Refresh()
Assert 'cay.exe keeps running' (-not $cay.HasExited)
Write-Host ('RAM after 15 s, no models: {0:N1} MB private, {1:N1} MB working set' -f
    ($cay.PrivateMemorySize64 / 1e6), ($cay.WorkingSet64 / 1e6))
Assert 'its data folder is made' (Test-Path $data)
Assert 'setup refuses while Cay runs' ((Start-Silent $Setup @()) -ne 0)
Stop-Process -Id $cay.Id -Force
$cay.WaitForExit()

$stt = Start-Process cmd -ArgumentList "/c `"`"$app\cay-stt.exe`" < nul`"" -PassThru -Wait -WindowStyle Hidden
Assert 'the speech worker starts, and ends when its input does' ($stt.ExitCode -eq 0)
# A worker from before the voice ignores this and ends with 0.
$voice = Start-Process "$app\cay-stt.exe" -ArgumentList '--voice', "$app\no-such-folder" -PassThru -Wait -WindowStyle Hidden
Assert "it holds Cay's voice, which says when its files are missing" ($voice.ExitCode -eq 1)

# As if the user had let it start with Windows.
Set-ItemProperty $run 'Cay' "`"$app\cay.exe`""
Assert 'it installs over itself' ((Start-Silent $Setup @()) -eq 0)
Assert 'an update leaves starting with Windows on' ((Get-ItemProperty $run).Cay)
Assert 'it uninstalls' ((Uninstall @()) -eq 0)
Assert 'its folder is gone' (-not (Test-Path $app))
Assert 'the Start menu entry is gone' (-not (Test-Path $link))
Assert 'it no longer starts with Windows' (-not (Get-ItemProperty $run).Cay)
Assert 'the data stays' (Test-Path $data)

Assert 'it installs again' ((Start-Silent $Setup @()) -eq 0)
Assert 'it uninstalls with its data' ((Uninstall @('/REMOVEDATA')) -eq 0)
for ($i = 0; $i -lt 20 -and (Test-Path $data); $i++) { Start-Sleep -Milliseconds 500 }
Assert 'the data is gone' (-not (Test-Path $data))
Assert 'no key of Cay is left' (-not (cmdkey /list | Select-String 'Cay/'))
