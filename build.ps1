<#
.SYNOPSIS
    Builds sc-loupedeck.exe (and optionally stages a portable Windows bundle).

.DESCRIPTION
    Generates the StarDeck plugin bundle art/manifest via `cargo xtask`, compiles
    the native Windows executable with Cargo, and stages a self-contained portable
    folder in `dist\sc-loupedeck\` containing the `.exe` and its required
    `com.cloudimperiumgames.stardeck.sdPlugin` bundle.

    If `protoc` is not already on PATH, the script automatically downloads the
    official Windows `protoc` binary into `target\tools\protoc` so builds work
    out of the box without manual PATH setup.

.PARAMETER Package
    Cargo package/binary to build. Defaults to `sc-loupedeck`.

.PARAMETER DebugBuild
    Build the debug profile instead of the optimized release profile.

.PARAMETER SkipArt
    Skip `cargo xtask` art/manifest regeneration when `manifest.json` already exists.
    Useful for fast incremental `.exe` rebuilds after code-only changes.

.PARAMETER NoBundle
    Only build the `.exe` under `target\`; skip staging the portable `dist\` folder.

.PARAMETER OutDir
    Destination directory for the portable folder. Defaults to `dist\<Package>`.

.PARAMETER Zip
    Also archive the staged portable folder into `dist\<Package>-windows-x64.zip`.

.PARAMETER NoDownloadProtoc
    Fail instead of automatically downloading `protoc` if it is not found on PATH.

.EXAMPLE
    .\build.ps1
    Generates art, builds `target\release\sc-loupedeck.exe`, and stages `dist\sc-loupedeck\`.

.EXAMPLE
    .\build.ps1 -SkipArt
    Fast rebuild of `sc-loupedeck.exe` reusing already-generated bundle art.

.EXAMPLE
    .\build.ps1 -Zip
    Full release build plus a distributable `dist\sc-loupedeck-windows-x64.zip`.
#>
[CmdletBinding()]
param(
    [ValidateSet('sc-loupedeck', 'sc-streamdeck')]
    [string]$Package = 'sc-loupedeck',

    [switch]$DebugBuild,

    [switch]$SkipArt,

    [switch]$NoBundle,

    [string]$OutDir,

    [switch]$Zip,

    [switch]$NoDownloadProtoc
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$RepoRoot = $PSScriptRoot
$BundleName = 'com.cloudimperiumgames.stardeck.sdPlugin'
$BundleDir = Join-Path $RepoRoot $BundleName
$ManifestPath = Join-Path $BundleDir 'manifest.json'
$ProfileName = if ($DebugBuild) { 'debug' } else { 'release' }
$ExeName = "$Package.exe"

if (-not $OutDir) {
    $OutDir = Join-Path $RepoRoot (Join-Path 'dist' $Package)
} elseif (-not [System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path $RepoRoot $OutDir
}

function Write-Step {
    param([string]$Message)
    Write-Host ""
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Invoke-Native {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @(),
        [switch]$AllowFailure
    )

    Write-Host "  > $FilePath $($Arguments -join ' ')" -ForegroundColor DarkGray
    $prevPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $FilePath @Arguments
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevPreference
    }

    if (-not $AllowFailure -and $code -ne 0) {
        throw "Command failed with exit code ${code}: $FilePath $($Arguments -join ' ')"
    }
    return $code
}

function Ensure-CargoOnPath {
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue) -and (Test-Path (Join-Path $cargoBin 'cargo.exe'))) {
        $env:PATH = "$cargoBin;$env:PATH"
    }

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "Rust/Cargo was not found on PATH. Install Rust 1.95+ from https://rustup.rs and re-run this script."
    }

    $rustcVersion = (& rustc --version)
    Write-Host "  rustc : $rustcVersion" -ForegroundColor Gray
    if ($rustcVersion -match 'rustc (\d+)\.(\d+)') {
        $major = [int]$Matches[1]
        $minor = [int]$Matches[2]
        if ($major -lt 1 -or ($major -eq 1 -and $minor -lt 95)) {
            Write-Warning "Cargo.toml requires Rust 1.95+, but detected $rustcVersion. Run 'rustup update' if the build fails."
        }
    }
}

function Check-MsvcBuildTools {
    if (Get-Command cl.exe -ErrorAction SilentlyContinue) {
        return
    }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($vsPath) {
            Write-Host "  MSVC  : $vsPath" -ForegroundColor Gray
            return
        }
    }

    Write-Warning "Visual Studio C++ Build Tools were not detected. If linking or FreeType compilation fails, install the 'Desktop development with C++' workload from Visual Studio Build Tools."
}

function Ensure-Protoc {
    if ($env:PROTOC -and (Test-Path $env:PROTOC)) {
        Write-Host "  protoc: $($env:PROTOC) (from `$env:PROTOC)" -ForegroundColor Gray
        return
    }

    $cmd = Get-Command protoc -ErrorAction SilentlyContinue
    if ($cmd) {
        Write-Host "  protoc: $($cmd.Source)" -ForegroundColor Gray
        return
    }

    $cachedDir = Join-Path $RepoRoot 'target\tools\protoc'
    $cachedExe = Join-Path $cachedDir 'bin\protoc.exe'
    if (Test-Path $cachedExe) {
        $env:PROTOC = $cachedExe
        Write-Host "  protoc: $cachedExe (cached)" -ForegroundColor Gray
        return
    }

    if ($NoDownloadProtoc) {
        throw "protoc was not found on PATH. Install it via 'winget install Google.Protobuf' or download from https://github.com/protocolbuffers/protobuf/releases and add it to PATH."
    }

    Write-Host "  protoc not found on PATH; downloading official Windows build into target\tools\protoc..." -ForegroundColor Yellow
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

    $downloadUrl = $null
    try {
        $headers = @{ 'User-Agent' = 'sc-loupedeck-build-script' }
        $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/protocolbuffers/protobuf/releases/latest' -Headers $headers -TimeoutSec 20
        $asset = $release.assets | Where-Object { $_.name -match '^protoc-.*-win64\.zip$' } | Select-Object -First 1
        if ($asset) {
            $downloadUrl = $asset.browser_download_url
        }
    } catch {
        Write-Host "  GitHub API lookup skipped ($($_.Exception.Message)); using fallback protoc release." -ForegroundColor DarkYellow
    }

    if (-not $downloadUrl) {
        $downloadUrl = 'https://github.com/protocolbuffers/protobuf/releases/download/v30.2/protoc-30.2-win64.zip'
    }

    $zipPath = Join-Path $RepoRoot 'target\tools\protoc-win64.zip'
    New-Item -ItemType Directory -Path (Split-Path $zipPath -Parent) -Force | Out-Null

    try {
        Invoke-WebRequest -Uri $downloadUrl -OutFile $zipPath -UseBasicParsing
        if (Test-Path $cachedDir) {
            Remove-Item -Path $cachedDir -Recurse -Force
        }
        Expand-Archive -Path $zipPath -DestinationPath $cachedDir -Force
        Remove-Item -Path $zipPath -Force -ErrorAction SilentlyContinue
    } catch {
        throw "Failed to download/extract protoc from $downloadUrl ($($_.Exception.Message)). Install it manually via 'winget install Google.Protobuf' and re-run."
    }

    if (-not (Test-Path $cachedExe)) {
        throw "Downloaded protoc archive did not contain bin\protoc.exe at $cachedExe."
    }

    $env:PROTOC = $cachedExe
    Write-Host "  protoc: $cachedExe (downloaded)" -ForegroundColor Green
}

function Resolve-ZlibIncludeDir {
    # Workaround for upstream freetype-sys 0.23.0 on Windows MSVC: its build.rs
    # hardcodes `-I libz-sys/src/zlib` instead of reading DEP_Z_INCLUDE, so cl.exe
    # cannot find zlib.h when compiling bundled libpng for xtask.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $registrySrc = Join-Path $cargoHome 'registry\src'

    $findHeader = {
        if (-not (Test-Path $registrySrc)) { return $null }
        Get-ChildItem -Path $registrySrc -Directory -ErrorAction SilentlyContinue |
            ForEach-Object { Get-ChildItem -Path $_.FullName -Directory -Filter 'libz-sys-*' -ErrorAction SilentlyContinue } |
            Sort-Object Name -Descending |
            ForEach-Object {
                $candidate = Join-Path $_.FullName 'src\zlib'
                if (Test-Path (Join-Path $candidate 'zlib.h')) { $candidate }
            } |
            Select-Object -First 1
    }

    $zlibDir = & $findHeader
    if (-not $zlibDir) {
        Write-Host "  Fetching crates to locate libz-sys zlib.h for xtask..." -ForegroundColor Gray
        Invoke-Native -FilePath 'cargo' -Arguments @('fetch') | Out-Null
        $zlibDir = & $findHeader
    }

    return $zlibDir
}

$stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
Push-Location $RepoRoot
try {
    Write-Step "Checking build prerequisites"
    Ensure-CargoOnPath
    Check-MsvcBuildTools
    Ensure-Protoc

    $shouldGenerateArt = (-not $SkipArt) -or (-not (Test-Path $ManifestPath))
    if ($shouldGenerateArt) {
        if ($SkipArt -and -not (Test-Path $ManifestPath)) {
            Write-Host "  -SkipArt was specified, but manifest.json does not exist yet; generating bundle art." -ForegroundColor Yellow
        }

        Write-Step "Generating StarDeck bundle art and manifest"

        $prevCflags = $env:CFLAGS
        $prevExtInclude = $env:EXTERNAL_INCLUDE
        try {
            $zlibDir = Resolve-ZlibIncludeDir
            if ($zlibDir) {
                if ($zlibDir -match '\s') {
                    $env:EXTERNAL_INCLUDE = if ($prevExtInclude) { "$zlibDir;$prevExtInclude" } else { $zlibDir }
                } else {
                    $env:CFLAGS = if ($prevCflags) { "$prevCflags /I$zlibDir" } else { "/I$zlibDir" }
                }
            }

            if (-not (Test-Path $ManifestPath)) {
                # First-time bootstrap writes manifest.json and then exits non-zero because art PNGs are not generated yet.
                $code = Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'generate') -AllowFailure
                if (-not (Test-Path $ManifestPath)) {
                    throw "Bootstrap 'cargo xtask generate' failed (exit code $code) before creating $ManifestPath."
                }
            }

            Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'placeholder-art') | Out-Null
            Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'brand-art')       | Out-Null
            Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'ann-art')         | Out-Null
            Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'asset-art')       | Out-Null
            Invoke-Native -FilePath 'cargo' -Arguments @('xtask', 'generate')        | Out-Null
        } finally {
            $env:CFLAGS = $prevCflags
            $env:EXTERNAL_INCLUDE = $prevExtInclude
        }
    } else {
        Write-Step "Skipping art generation (-SkipArt)"
    }

    Write-Step "Building $ExeName ($ProfileName)"
    $buildArgs = @('build', '-p', $Package)
    if (-not $DebugBuild) {
        $buildArgs += '--release'
    }
    Invoke-Native -FilePath 'cargo' -Arguments $buildArgs | Out-Null

    $builtExe = Join-Path $RepoRoot (Join-Path 'target' (Join-Path $ProfileName $ExeName))
    if (-not (Test-Path $builtExe)) {
        throw "Build completed, but expected binary was not found at $builtExe"
    }

    $stagedExe = $null
    $zipFile = $null

    if (-not $NoBundle) {
        Write-Step "Staging portable folder at $OutDir"
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
        $stagedExe = Join-Path $OutDir $ExeName
        Copy-Item -Path $builtExe -Destination $stagedExe -Force

        $stagedBundle = Join-Path $OutDir $BundleName
        if (Test-Path $stagedBundle) {
            Remove-Item -Path $stagedBundle -Recurse -Force
        }
        Copy-Item -Path $BundleDir -Destination $stagedBundle -Recurse -Force

        # Keep the sc-loupedeck portable bundle clean if sc-streamdeck.exe was previously staged in the repo bundle.
        if ($Package -eq 'sc-loupedeck') {
            $staleStreamDeckExe = Join-Path $stagedBundle 'sc-streamdeck.exe'
            if (Test-Path $staleStreamDeckExe) {
                Remove-Item -Path $staleStreamDeckExe -Force
            }
        }

        if ($Zip) {
            Write-Step "Creating portable zip archive"
            $zipFile = Join-Path (Split-Path $OutDir -Parent) "$Package-windows-x64.zip"
            if (Test-Path $zipFile) {
                Remove-Item -Path $zipFile -Force
            }
            Compress-Archive -Path $OutDir -DestinationPath $zipFile -Force
        }
    }

    $stopwatch.Stop()
    $exeSizeMb = [Math]::Round((Get-Item $builtExe).Length / 1MB, 2)

    Write-Host ""
    Write-Host "Build succeeded in $([Math]::Round($stopwatch.Elapsed.TotalSeconds, 1))s!" -ForegroundColor Green
    Write-Host "  Executable : $builtExe ($exeSizeMb MB)"
    if ($stagedExe) {
        Write-Host "  Portable   : $stagedExe"
    }
    if ($zipFile) {
        Write-Host "  Archive    : $zipFile"
    }

    if ($Package -eq 'sc-loupedeck') {
        $runExe = if ($stagedExe) { $stagedExe } else { $builtExe }
        Write-Host ""
        Write-Host "Quick start:" -ForegroundColor Cyan
        Write-Host "  List devices : `"$runExe`" --list-ports"
        Write-Host "  Run live     : `"$runExe`""
        Write-Host "  Demo mode    : `"$runExe`" --demo"
        Write-Host "  Web sim only : `"$runExe`" --simulate --demo"
    }
} finally {
    Pop-Location
}
