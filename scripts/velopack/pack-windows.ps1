[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $WorkDirectory,
    [switch] $Sign,
    [string] $CargoTargetDirectory,
    [string] $PackId = 'RemnifoldApp',
    [string] $PackVersion,
    [string] $Binary
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Pack the installer on Windows x64.'
}
if ($Sign -and ($PackId -ne 'RemnifoldApp' -or $PackVersion -or $Binary)) {
    throw '-Sign cannot be combined with -PackId, -PackVersion or -Binary (those are for isolated validation packages).'
}
if ($PackId -notmatch '^[A-Za-z][A-Za-z0-9]*$') { throw 'PackId must be alphanumeric.' }
if (![IO.Path]::IsPathFullyQualified($WorkDirectory)) {
    throw 'Specify an absolute path to an empty work directory.'
}
$work = Get-Item -LiteralPath $WorkDirectory -Force
if (!$work.PSIsContainer -or
    (Get-ChildItem -LiteralPath $work.FullName -Force | Select-Object -First 1)) {
    throw 'The work directory must be an empty, ordinary directory.'
}
for ($folder = $work; $null -ne $folder; $folder = $folder.Parent) {
    if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "The work path contains a reparse point: $($folder.FullName)"
    }
}
$vpkVersion = (Invoke-RestMethod 'https://api.nuget.org/v3-flatcontainer/vpk/index.json' -TimeoutSec 30).versions |
    Where-Object { $_ -notmatch '-' } | Select-Object -Last 1
if (!$vpkVersion) {
    throw 'Could not resolve the latest stable vpk version from NuGet.'
}
Write-Host "vpk latest stable: $vpkVersion"
$cargoToml = Get-Content -LiteralPath (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'native/Cargo.toml') -Raw
if ($cargoToml -notmatch '(?m)^velopack\s*=\s*\{[^}]*version\s*=\s*"=?([^"]+)"') {
    throw 'Could not read the velopack crate version from native/Cargo.toml.'
}
if ($Matches[1] -ne $vpkVersion) {
    throw "The velopack crate ($($Matches[1])) and the latest stable vpk ($vpkVersion) differ. Update the velopack crate to the latest stable version (and re-check native/src/app_update/trust.rs against the new nupkg layout) and re-run."
}
$installedVpk = dotnet tool list --global |
    Select-String -Pattern '^vpk\s+' |
    ForEach-Object { ($_.Line -split '\s+')[1] } |
    Select-Object -First 1
if ($installedVpk -ne $vpkVersion) {
    if ($installedVpk) {
        dotnet tool uninstall --global vpk
    }
    dotnet tool install --global vpk --version $vpkVersion
}
$vpkHelp = (vpk --help 2>&1 | Out-String) -replace "`e\[[0-9;]*m", ''
if ($vpkHelp -notmatch "\bVelopack CLI $([regex]::Escape($vpkVersion))\b") {
    Write-Host $vpkHelp
    throw "Velopack CLI $vpkVersion could not start."
}

$signing = @()
$signerCommonName = 'Open Source Developer Yuichiro Shinozaki'
if ($Sign) {
    . (Join-Path $PSScriptRoot 'Sigilune.Common.ps1')
    $sigilune = Resolve-SigiluneExe
    Connect-Sigilune -SigiluneExe $sigilune
    $signing = @(
        '--signParallel', '1',
        '--signTemplate', "`"$sigilune`" sign --replace {{file}}"
    )
}

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$build = if ($CargoTargetDirectory) {
    if (![IO.Path]::IsPathFullyQualified($CargoTargetDirectory)) { throw 'Specify an absolute path for the Cargo target directory.' }
    $CargoTargetDirectory
} else {
    Join-Path $work.FullName 'target'
}
$payload = Join-Path $work.FullName 'payload'
$packages = Join-Path $work.FullName 'packages'
$temp = Join-Path $work.FullName 'temp'
New-Item -ItemType Directory -Path $payload, $packages, $temp | Out-Null

$previousTemp = $env:TEMP
$previousTmp = $env:TMP
Push-Location -LiteralPath $repo
try {
    $env:TEMP = $temp
    $env:TMP = $temp
    if (!$PackVersion) {
        $metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
        $PackVersion = ($metadata.packages | Where-Object name -eq 'remnifold').version
    }
    if ($Binary) {
        if (![IO.Path]::IsPathFullyQualified($Binary) -or !(Test-Path -LiteralPath $Binary -PathType Leaf)) {
            throw 'Binary must be an absolute path to an existing remnifold.exe.'
        }
        Copy-Item -LiteralPath $Binary -Destination (Join-Path $payload 'remnifold.exe')
    } else {
        cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir $build --bin remnifold
        Copy-Item -LiteralPath (Join-Path $build 'x86_64-pc-windows-msvc/release/remnifold.exe') -Destination $payload
    }
    Copy-Item -LiteralPath (Join-Path $repo 'LICENSE'), (Join-Path $repo 'README.md'), (Join-Path $repo 'CHANGELOG.md') -Destination $payload
    $packOptions = @(
        '--packId', $PackId,
        '--packTitle', 'Remnifold',
        '--packAuthors', 'Kagayoi',
        '--packVersion', $PackVersion,
        '--channel', 'win',
        '--runtime', 'win-x64',
        '--instLocation', 'PerUser',
        '--mainExe', 'remnifold.exe',
        '--icon', (Join-Path $repo 'assets/icon/remnifold.ico'),
        '--packDir', $payload,
        '--outputDir', $packages,
        '--shortcuts', 'StartMenuRoot',
        '--noPortable',
        '--delta', 'None'
    )
    vpk pack @packOptions @signing
    $setup = Join-Path $packages "$PackId-win-Setup.exe"
    if (!(Test-Path -LiteralPath $setup -PathType Leaf)) { throw 'Setup executable was not generated.' }
    foreach ($required in @('releases.win.json', "$PackId-$PackVersion-full.nupkg")) {
        if (!(Test-Path -LiteralPath (Join-Path $packages $required) -PathType Leaf)) { throw "Update feed file was not generated: $required" }
    }
    Copy-Item -LiteralPath $setup -Destination (Join-Path $packages "$PackId-$PackVersion-win-Setup.exe")
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $bootstrap = Join-Path $packages "remnifold-bootstrap-$PackVersion-x86_64-pc-windows-msvc.exe"
    $bootstrapArchive = [IO.Compression.ZipFile]::OpenRead((Join-Path $packages "$PackId-$PackVersion-full.nupkg"))
    try {
        $bootstrapEntries = @($bootstrapArchive.Entries | Where-Object { $_.FullName -ieq 'lib/app/remnifold.exe' })
        if ($bootstrapEntries.Count -ne 1) { throw 'The full nupkg must contain exactly one lib/app/remnifold.exe.' }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($bootstrapEntries[0], $bootstrap)
    } finally {
        $bootstrapArchive.Dispose()
    }
    if (!(Test-Path -LiteralPath $bootstrap -PathType Leaf)) { throw 'Bootstrap executable was not generated.' }
    if ($Sign) {
        $signature = Get-AuthenticodeSignature -LiteralPath $setup
        if ($signature.Status -ne 'Valid' -or
            $signature.SignerCertificate.Subject -notlike "CN=$signerCommonName*" -or
            !$signature.TimeStamperCertificate) {
            throw 'Setup failed Authenticode verification (signer and timestamp).'
        }
        $bootstrapSignature = Get-AuthenticodeSignature -LiteralPath $bootstrap
        if ($bootstrapSignature.Status -ne 'Valid' -or
            $bootstrapSignature.SignerCertificate.Subject -notlike "CN=$signerCommonName*" -or
            !$bootstrapSignature.TimeStamperCertificate) {
            throw 'Bootstrap executable failed Authenticode verification (signer and timestamp).'
        }
        Write-Host "Bootstrap SHA256 $((Get-FileHash -LiteralPath $bootstrap -Algorithm SHA256).Hash)"
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $nupkg = Join-Path $packages "$PackId-$PackVersion-full.nupkg"
        $archive = [IO.Compression.ZipFile]::OpenRead($nupkg)
        try {
            $names = @($archive.Entries | ForEach-Object { $_.FullName })
            if (@($names | Where-Object { $_ -ieq 'lib/app/remnifold.exe' }).Count -ne 1) { throw 'The full nupkg must contain exactly one lib/app/remnifold.exe.' }
            if (@($names | Where-Object { $_ -ieq 'lib/app/Squirrel.exe' }).Count -ne 1) { throw 'The full nupkg must contain exactly one lib/app/Squirrel.exe.' }
            $verified = 0
            foreach ($entry in @($archive.Entries | Where-Object { $_.FullName -match '(?i)\.(exe|dll)$' })) {
                $extracted = Join-Path $temp ("verify-{0}.bin" -f [Guid]::NewGuid().ToString('N'))
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $extracted)
                $inner = Get-AuthenticodeSignature -LiteralPath $extracted
                Remove-Item -LiteralPath $extracted -Force
                if ($inner.Status -ne 'Valid' -or $inner.SignerCertificate.Subject -notlike "CN=$signerCommonName*") {
                    throw "$($entry.FullName) inside the full nupkg failed Authenticode verification ($($inner.Status))."
                }
                $verified++
            }
            Write-Host "Verified the signer of $verified executable(s) inside the full nupkg."
        } finally {
            $archive.Dispose()
        }
    }
    Get-FileHash -LiteralPath $setup -Algorithm SHA256
} finally {
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
    Pop-Location
}
