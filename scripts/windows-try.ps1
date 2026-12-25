# Tries the Windows version on a Windows that nobody uses, as in the workflow:
# windows-try.ps1 SETUP TESTS. It installs and uninstalls Demuse, so don't run
# it where Demuse is in use. What happened is in the folder "out".
param([string]$Setup, [string]$Tests)
$ErrorActionPreference = "Stop"
$bad = @()
function Check($what, $ok) { if ($ok) { Write-Host "ok    $what" } else { Write-Host "WRONG $what"; $script:bad += $what } }
$out = New-Item -ItemType Directory -Force out
$Tests = Resolve-Path $Tests
$app = "$env:LOCALAPPDATA\Programs\Demuse"
$entry = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Demuse"
function Running { @(Get-Process demuse -ErrorAction Ignore).Count }
function Picture($name) {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $p = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    try { [System.Drawing.Graphics]::FromImage($p).CopyFromScreen(0, 0, 0, 0, $p.Size); $p.Save("$out\$name.png") } catch { Write-Host "no picture: $_" }
}

Start-Process $Setup "/S" -Wait
Check "it installs" ((Test-Path "$app\demuse.exe") -and (Test-Path "$app\tools\ffmpeg.exe") -and (Test-Path $entry))
Check "it's in the Start menu" (Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Demuse.lnk")
foreach ($t in @(@("yt-dlp", "--version"), @("ffmpeg", "-version"), @("ffprobe", "-version"), @("deno", "--version"), @("7z", "i"))) {
    & "$app\tools\$($t[0]).exe" $t[1] *> "$out\$($t[0]).txt"
    Check "$($t[0]) runs" ($LASTEXITCODE -eq 0)
}

# The machine has no graphics card, so a program does its work.
curl.exe -fsSL --retry 5 -o mesa.7z https://github.com/pal1000/mesa-dist-win/releases/download/26.3.2/mesa3d-26.3.2-release-msvc.7z
if ((Get-FileHash mesa.7z).Hash -ne "C84F03AB5732298821E9D72C9D459F5301A1F1A98CE9A195F0E5FABFC8056D08") { throw "mesa.7z isn't what it should be" }
& "$app\tools\7z.exe" x -y -bso0 mesa.7z -omesa x64
foreach ($d in $app, $Tests) { Copy-Item mesa\x64\opengl32.dll, mesa\x64\libgallium_wgl.dll $d }
$env:GALLIUM_DRIVER = "llvmpipe"

# The tests. Those that look at the clock don't share the machine with those that
# keep it busy, nor with each other.
$env:PATH = "$app\tools;$env:PATH"
foreach ($group in @("lib", "unpack", "login"), @("engine", "proxy"), @("files"), @("torrents"), @("videos")) {
    $runs = foreach ($t in $group) {
        @{ name = $t; p = Start-Process "$Tests\$t.exe" -WorkingDirectory $Tests -PassThru -NoNewWindow -RedirectStandardOutput "$out\test-$t.txt" -RedirectStandardError "$out\test-$t.err.txt" }
    }
    foreach ($r in $runs) {
        $null = $r.p.Handle
        $over = $r.p.WaitForExit(300000)
        if (!$over) { $r.p.Kill() }
        Check "tests: $($r.name)" ($over -and $r.p.ExitCode -eq 0)
        Select-String "^test result|FAILED|panicked" "$out\test-$($r.name).txt" -Context 0, 4 | ForEach-Object { Write-Host "      $_" }
    }
}

# The window, with input from a script.
$env:DEMUSE_DATA = "$out\data"; $env:DEMUSE_SHOTS = "$out"; $env:DEMUSE_DEMO = "1"
$env:DEMUSE_SCRIPT = "size 980 640;wait 1500;click 100 168;wait 500;shot window;quit"
$p = Start-Process "$Tests\window.exe" -PassThru; $null = $p.Handle
Check "the window opens and closes" ($p.WaitForExit(60000) -and $p.ExitCode -eq 0 -and (Test-Path "$out\window.ppm"))
if (Test-Path "$out\window.ppm") { & "$app\tools\ffmpeg.exe" -v error -y -i "$out\window.ppm" "$out\window.png"; Remove-Item "$out\window.ppm" }
Remove-Item Env:DEMUSE_DATA, Env:DEMUSE_SHOTS, Env:DEMUSE_DEMO, Env:DEMUSE_SCRIPT

# The installed one: a second start, an update while it runs, and its end.
Start-Process "$app\demuse.exe"; Start-Sleep 8
Check "it runs" ((Running) -eq 1)
Picture "desktop"
$p = Start-Process "$app\demuse.exe" "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Test" -PassThru
$over = $p.WaitForExit(15000)
# One that has just ended is still counted for a moment.
for ($i = 0; $i -lt 20 -and (Running) -ne 1; $i++) { Start-Sleep -Milliseconds 100 }
Write-Host "      ended: $over, running: $(Running), looked again: $i"
Check "a second start hands its link over" ($over -and (Running) -eq 1)
Start-Sleep 3; Picture "magnet"
Start-Process $Setup "/S" -Wait
Check "it updates while it runs" ((Running) -eq 0 -and (Test-Path "$app\demuse.exe"))

# It updates itself: a test build says it's older, finds the update in a folder,
# and a script clicks "Update". First only the program is new, then the other
# programs are too, which takes the installer.
$from = "$Tests\update"
Copy-Item $Setup, (Join-Path (Split-Path $Setup) "demuse-*-windows-x86_64.tar.gz") $from
$want = (Get-FileHash "$app\demuse.exe").Hash
$env:DEMUSE_DATA = "$out\data2"; $env:DEMUSE_SHOTS = "$out"; $env:DEMUSE_VERSION = "0.0.9"
$env:DEMUSE_UPDATES = $from; $env:DEMUSE_UPDATE_KEY = (Get-Content "$from\key.txt").Trim()
New-Item -ItemType Directory -Force "$out\data2" | Out-Null
'{"torrent_asked": true}' | Set-Content "$out\data2\settings.json"
# The installer runs the new demuse.exe for a moment too, so it has to be done.
function Updated { !(Get-Process "Demuse-Setup*" -ErrorAction Ignore) -and (Running) -eq 1 -and (Get-FileHash "$app\demuse.exe").Hash -eq $want }
foreach ($how in "program", "installer") {
    Copy-Item "$Tests\window.exe" "$app\demuse.exe" -Force
    if ($how -eq "installer") { "older" | Set-Content "$app\tools\set.txt" }
    $env:DEMUSE_SCRIPT = "size 980 640;wait 9000;click 694 20;wait 800;shot update-$how;click 657 368;wait 60000;quit"
    $old = Start-Process "$app\demuse.exe" -PassThru; $null = $old.Handle
    $over = $old.WaitForExit(50000)
    for ($i = 0; $i -lt 80 -and !(Updated); $i++) { Start-Sleep -Milliseconds 500 }
    Check "it updates itself ($how)" ($over -and (Updated))
    Check "the other programs fit ($how)" ((Get-Content "$app\tools\set.txt") -notmatch "older")
    # It tidies up a few seconds after its start.
    Start-Sleep 9; Picture "updated-$how"
    Check "nothing is left behind ($how)" (!(Test-Path "$app\demuse-*.exe") -and !(Test-Path "$out\data2\update"))
    if (!$over) { $old.Kill() }
    Start-Process "$app\demuse.exe" "--quit" -Wait
    for ($i = 0; $i -lt 60 -and (Running) -ne 0; $i++) { Start-Sleep -Milliseconds 250 }
    if (Test-Path "$out\update-$how.ppm") { & "$app\tools\ffmpeg.exe" -v error -y -i "$out\update-$how.ppm" "$out\update-$how.png"; Remove-Item "$out\update-$how.ppm" }
}
Remove-Item Env:DEMUSE_DATA, Env:DEMUSE_SHOTS, Env:DEMUSE_VERSION, Env:DEMUSE_UPDATES, Env:DEMUSE_UPDATE_KEY, Env:DEMUSE_SCRIPT

Start-Process "$app\demuse.exe" "--hidden"; Start-Sleep 5
Check "it starts hidden" ((Running) -eq 1 -and (Get-Process demuse).MainWindowHandle -eq 0)
Remove-Item "$app\opengl32.dll", "$app\libgallium_wgl.dll" -ErrorAction Ignore
Start-Process "$app\uninstall.exe" "/S" -Wait
for ($i = 0; $i -lt 40 -and (Test-Path $app); $i++) { Start-Sleep -Milliseconds 500 }
Remove-Item "$app\opengl32.dll", "$app\libgallium_wgl.dll" -ErrorAction Ignore
Check "it's gone afterwards" ((Running) -eq 0 -and !(Test-Path "$app\demuse.exe") -and !(Test-Path "$app\tools") -and !(Test-Path $entry))
Check "the list stays" (Test-Path "$env:LOCALAPPDATA\demuse\settings.json")

if ($bad) { Write-Host "`nWrong: $($bad -join ', ')"; exit 1 }
