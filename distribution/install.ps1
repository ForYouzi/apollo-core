# Installs apollo-core on Windows, or updates it:
#
#   powershell -c "irm https://github.com/ForYouzi/apollo-core/releases/latest/download/install.ps1 | iex"
#
# Into %LOCALAPPDATA%\Programs\apollo-core (apollo-core.exe, apc.exe, which is a
# link to it, and Microsoft's ConPTY), added to your PATH. One that is already
# there is swapped the planned way (apc update --from): running terminals keep
# running. Another program called apollo-core stops this; one called apc stays,
# and then only apollo-core is installed. No admin needed.
# APC_VERSION=0.0.1 picks a version; APC_RELEASES_URL points at another server
# (tests, mirrors); APC_INSTALL_DIR installs elsewhere.
#
# `-File install.ps1 <release zip> [session]` installs from a zip already
# here, checked by whoever put it here, and removes both files after
# (`apc machine add` from another machine does that).

# Its own scope: under `irm | iex` it would otherwise set the caller's variables.
& {
$zip, $session = $args
if ($session) { $env:APC_SESSION = $session }
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

# throw, not exit: under `irm | iex`, exit would close the person's window.
function Fail($why) { throw "apollo-core: $why" }

$releases = "https://github.com/ForYouzi/apollo-core/releases"
$dir = if ($env:APC_INSTALL_DIR) { $env:APC_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\apollo-core" }
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($arch -ne "AMD64") { Fail "no build for $arch Windows yet (x64 only)" }
$target = "windows-x86_64"
# Windows' own tar opens zips; Git Bash's, often first on PATH, can't.
$tar = Join-Path $env:SystemRoot "System32\tar.exe"
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue) -or -not (Test-Path $tar)) {
    Fail "needs curl.exe and tar.exe (Windows 10 1803 or newer)"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) "apc-install-$PID"
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
  if ($zip) {
    Copy-Item $zip "$tmp\core.zip"
  } else {
    $manifest = if ($env:APC_RELEASES_URL) {
        "$($env:APC_RELEASES_URL.TrimEnd("/"))/core/$(if ($env:APC_VERSION) { "$($env:APC_VERSION)/manifest.json" } else { "latest.json" })"
    } elseif ($env:APC_VERSION) { "$releases/download/v$($env:APC_VERSION)/manifest.json" } else { "$releases/latest/download/manifest.json" }
    curl.exe -fsSL $manifest -o "$tmp\manifest.json"
    if ($LASTEXITCODE) { Fail "cannot reach $manifest" }
    $m = Get-Content -Raw "$tmp\manifest.json" | ConvertFrom-Json
    $t = $m.targets.$target
    if (-not $t.url -or -not $t.sha256) { Fail "no build for $target in $manifest" }

    curl.exe -fsSL $t.url -o "$tmp\core.zip"
    if ($LASTEXITCODE) { Fail "download failed: $($t.url)" }
    # .NET, not Get-FileHash: that one fails when PowerShell 7 starts 5.1.
    $stream = [IO.File]::OpenRead("$tmp\core.zip")
    try { $got = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($stream) | ForEach-Object { $_.ToString("x2") }) } finally { $stream.Close() }
    if ($got -ne $t.sha256) { Fail "the download is damaged (checksum mismatch); try again" }
  }
    New-Item -ItemType Directory -Force "$tmp\core" | Out-Null
    & $tar -xf "$tmp\core.zip" -C "$tmp\core"
    if ($LASTEXITCODE -or -not (Test-Path "$tmp\core\conpty\conpty.dll")) { Fail "the download is not complete" }
    # A version before 0.0.2 is only called apc.
    $name = if (Test-Path "$tmp\core\apollo-core.exe") { "apollo-core.exe" } else { "apc.exe" }
    $new = "$tmp\core\$name"
    $version = (& $new --version) -replace "^apollo-core ", ""
    if ($LASTEXITCODE) { Fail "the downloaded program does not run on this machine" }

    New-Item -ItemType Directory -Force $dir | Out-Null
    # What is in the place of a name: nothing, one of ours, or another program, which is never replaced.
    function Place($file) {
        if (-not (Test-Path "$dir\$file")) { return "free" }
        # As one string: of a program that says nothing, -match would compare nothing.
        if ("$(& "$dir\$file" --version)" -match "^apollo-core ") { "ours" } else { "taken" }
    }
    $short = Place "apc.exe"
    if ((Place $name) -eq "taken") { Fail "$dir\$name is another program; move it, or set APC_INSTALL_DIR" }
    $exe = "apollo-core.exe", "apc.exe" | Where-Object { (Place $_) -eq "ours" } | Select-Object -First 1
    if ($exe) {
        # Swapped the planned way, so its terminals keep running. v0.0.1 only takes an apc.exe.
        if (-not (Test-Path "$tmp\core\$exe")) { Copy-Item $new "$tmp\core\$exe" }
        & "$dir\$exe" update --from "$tmp\core\$exe" | Out-Null
        if ($LASTEXITCODE) { Fail "updating $dir\$exe failed (see above)" }
        Write-Host "apollo-core updated to $version."
    } else {
        Copy-Item -Recurse -Force $new, "$tmp\core\conpty" $dir
        if ($name -eq "apollo-core.exe" -and $short -eq "free") {
            # Where the disk has no hard links, a copy.
            try { New-Item -ItemType HardLink -Path "$dir\apc.exe" -Target "$dir\$name" | Out-Null } catch { Copy-Item "$dir\$name" "$dir\apc.exe" }
        }
        Write-Host "apollo-core $version installed into $dir."
    }
    $command = "apc"
    if ($short -eq "taken") {
        $command = "apollo-core"
        Write-Host "$dir\apc.exe is another program and stays: here the command is only apollo-core."
    }
    Copy-Item -Recurse -Force "$tmp\core\THIRD-PARTY-NOTICES" $dir -ErrorAction SilentlyContinue

    # The raw user PATH, so %VARIABLES% in it stay unexpanded and keep their type.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    $raw = [string]$key.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $listed = $raw -split ";" | Where-Object { $_.Trim().TrimEnd("\") -ieq $dir.TrimEnd("\") }
    if (-not $listed) {
        $kind = if ($key.GetValueNames() -contains "Path") { $key.GetValueKind("Path") } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        $key.SetValue("Path", $(if ($raw) { "$($raw.TrimEnd(';'));$dir" } else { $dir }), $kind)
        # Setting any user variable tells running programs the environment changed.
        [Environment]::SetEnvironmentVariable("APC_INSTALLING", "1", "User")
        [Environment]::SetEnvironmentVariable("APC_INSTALLING", $null, "User")
        Write-Host "Added $dir to your PATH: new terminals have it."
    }
    $key.Close()
    if (($env:Path -split ";") -notcontains $dir) { $env:Path += ";$dir" }
    Write-Host "Agents: $command --skill. People: $command --help."
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    if ($zip) { Remove-Item -Force $zip, $PSCommandPath -ErrorAction SilentlyContinue }
}
} @args
