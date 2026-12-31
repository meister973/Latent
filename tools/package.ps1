# Builds the program to ship and packs it with everything that belongs to it.
#
# Usage: pwsh tools/package.ps1
# Writes out/Latent-VERSION-windows.zip. Takes some minutes.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
# Messages about errors name source files. Without this they would tell everyone the name of the user
# who built the program. These flags take the place of those in .cargo/config.toml.
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME ".cargo" }
$flags = "-C", "target-feature=+crt-static", "--remap-path-prefix=$cargo=cargo",
    "--remap-path-prefix=$PWD=latent"
$before = $env:CARGO_ENCODED_RUSTFLAGS
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
cargo build --profile dist --bin latent
$failed = $LASTEXITCODE
$env:CARGO_ENCODED_RUSTFLAGS = $before
if ($failed) { throw "The build failed" }
$program = "target/dist/latent.exe"

# These are missing on a new computer, and the program wouldn't start.
$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Resolve-Path $program)))
$missing = [regex]::Matches($text, '(?i)\b(vcruntime|msvcp|ucrtbase|api-ms-win-crt)[\w-]*\.dll') |
    ForEach-Object Value | Sort-Object -Unique
if ($missing) { throw "The program needs $missing. Is crt-static in use?" }
if ($text -match [regex]::Escape($HOME).Replace("\\", "[\\/]")) { throw "The program contains the path $HOME" }
$shown = (Get-Item $program).VersionInfo.ProductVersion
if (-not $shown.StartsWith($version)) { throw "The program says it is version $shown, not $version" }

$name = "Latent-$version-windows"
$folder = Join-Path "out" $name
New-Item -ItemType Directory -Force $folder | Out-Null
Copy-Item $program $folder
Copy-Item LICENSE $folder
Copy-Item CHANGELOG.md (Join-Path $folder "What's new.txt")
$guide = (Get-Content data/tester-guide.txt -Raw) -replace "VERSION", $version
Set-Content (Join-Path $folder "Read me.txt") $guide -NoNewline
python tools/third-party.py (Join-Path $folder "THIRD-PARTY.txt")
if ($LASTEXITCODE) { throw "The licenses are incomplete" }
Compress-Archive $folder "$folder.zip" -Force
Get-Item "$folder.zip" | Select-Object FullName, Length
