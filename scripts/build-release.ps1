# Builds the portable release snippy.exe.
#
# Rust records source paths in the binary (panic and error locations). They would include the
# builder's user profile and checkout folder, so they are rewritten to neutral prefixes here:
# the user profile (Cargo registry, rustup toolchains) becomes "~" and the checkout "snippy".

$ErrorActionPreference = 'Stop'

# Returns the real on-disk casing of a directory path so rustc's case-sensitive
# `--remap-path-prefix` matches the canonical paths Cargo passes on Windows.
function Get-ExactPath([string]$Path) {
    if (-not $Path) { return $null }
    try {
        $resolved = (Resolve-Path -LiteralPath $Path -ErrorAction Stop).ProviderPath
        $item = Get-Item -LiteralPath $resolved -ErrorAction Stop
        $parts = [System.Collections.Generic.List[string]]::new()
        $current = $item
        while ($current.Parent) {
            $parent = $current.Parent
            $exact = $parent.GetFileSystemInfos($current.Name)[0].Name
            $parts.Add($exact)
            $current = $parent
        }
        $rootDrive = $current.FullName.TrimEnd('\').ToUpperInvariant()
        $parts.Reverse()
        return ($rootDrive + '\' + ($parts -join '\')).TrimEnd('\')
    } catch {
        return $Path
    }
}

$root = Get-ExactPath (Split-Path -Parent $PSScriptRoot)

$prefixes = [ordered]@{}
if ($env:USERPROFILE) { $prefixes[(Get-ExactPath $env:USERPROFILE)] = '~' }
if ($env:CARGO_HOME) { $prefixes[(Get-ExactPath $env:CARGO_HOME)] = 'cargo' }
if ($env:RUSTUP_HOME) { $prefixes[(Get-ExactPath $env:RUSTUP_HOME)] = 'rustup' }
if ($env:CARGO_TARGET_DIR) { $prefixes[(Get-ExactPath $env:CARGO_TARGET_DIR)] = 'target' }
# Listed last so it wins when the checkout sits inside the user profile.
$prefixes[$root] = 'snippy'

$flags = foreach ($entry in $prefixes.GetEnumerator()) {
    if ($entry.Key) { "--remap-path-prefix=$($entry.Key)=$($entry.Value)" }
}
$previousRustflags = $env:CARGO_ENCODED_RUSTFLAGS
$encoded = $flags -join [char]0x1F
# Preserve any pre-existing CARGO_ENCODED_RUSTFLAGS while appending our remap flags.
$env:CARGO_ENCODED_RUSTFLAGS = if ($previousRustflags) {
    $previousRustflags + [char]0x1F + $encoded
} else {
    $encoded
}

Push-Location $root
try {
    # The disk this builds on may be nearly full: drop the debug build and the previous release
    # build of Snippy itself (dependencies are kept, so only Snippy is compiled again).
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'src-tauri\target' }
    Remove-Item (Join-Path $target 'debug') -Recurse -Force -ErrorAction SilentlyContinue
    cargo clean --release --package snippy --manifest-path (Join-Path $root 'src-tauri\Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw "cargo clean failed with exit code $LASTEXITCODE" }

    $localTauri = Join-Path $root 'node_modules\.bin\tauri.cmd'
    if (Test-Path -LiteralPath $localTauri) {
        & $localTauri build
    } elseif (Get-Command cargo-tauri -ErrorAction SilentlyContinue) {
        cargo tauri build
    } else {
        throw "Tauri CLI not found: run 'npm ci' or install 'cargo-tauri'."
    }
    if ($LASTEXITCODE -ne 0) { throw "tauri build failed with exit code $LASTEXITCODE" }
} finally {
    if ($null -eq $previousRustflags) {
        Remove-Item Env:\CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:CARGO_ENCODED_RUSTFLAGS = $previousRustflags
    }
    Pop-Location
}
