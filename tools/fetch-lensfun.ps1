#Requires -Version 7.4
<#
.SYNOPSIS
    Makes ..\data\lensfun.xml.z from the free lens database of the lensfun project.

.DESCRIPTION
    Downloads one fixed version, checks it, and leaves out what Latent doesn't use: comments, spaces
    between tags and names in languages other than English. The numbers stay as they are. Only run it
    to move to a newer version; the result is part of the repo. The data is CC BY-SA 3.0, and the
    changed copy is offered under CC BY-SA 4.0, see ..\data\README.md.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Commit = '87f8212fb2378b23f40b02cb9c826894970ebb3a'
$Work = Join-Path ([IO.Path]::GetTempPath()) "latent-lensfun-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory $Work | Out-Null
try {
    $Archive = Join-Path $Work 'lensfun.zip'
    Invoke-WebRequest "https://codeload.github.com/lensfun/lensfun/zip/$Commit" -OutFile $Archive
    Expand-Archive $Archive $Work
    $Files = Get-ChildItem (Join-Path $Work "lensfun-$Commit/data/db") -Filter *.xml | Sort-Object Name -Culture ''
    if ($Files.Count -lt 50) { throw "Only $($Files.Count) files in the database" }
    $Text = ($Files | ForEach-Object { [IO.File]::ReadAllText($_.FullName) }) -join ''
    $Text = $Text -replace '(?s)<!--.*?-->' -replace '<!DOCTYPE[^>]*>' -replace '</?lensdatabase[^>]*>' -replace '<\?xml[^>]*>'
    $Text = $Text -replace '<(model|maker|name) lang="(?!en")[^"]*">[^<]*</\1>'
    $Text = $Text -replace '\s+', ' ' -replace '> <', '><'
    $Data = Join-Path $PSScriptRoot '../data'
    New-Item -ItemType Directory -Force $Data | Out-Null
    $Out = [IO.File]::Create((Join-Path $Data 'lensfun.xml.z'))
    try {
        $Pack = [IO.Compression.ZLibStream]::new($Out, [IO.Compression.CompressionLevel]::SmallestSize)
        $Bytes = [Text.UTF8Encoding]::new($false).GetBytes($Text)
        $Pack.Write($Bytes, 0, $Bytes.Length)
        $Pack.Dispose()
    } finally { $Out.Dispose() }
    "{0:N0} lenses, {1:N0} KB unpacked, {2:N0} KB packed" -f ([regex]::Matches($Text, '<lens>').Count),
        ($Bytes.Length / 1KB), ((Get-Item (Join-Path $Data 'lensfun.xml.z')).Length / 1KB)
} finally {
    Remove-Item -Recurse -Force $Work
}
