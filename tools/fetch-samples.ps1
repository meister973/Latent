#Requires -Version 7.4
<#
.SYNOPSIS
    Downloads the camera-raw test corpus into ..\samples (relative to this script).

.DESCRIPTION
    Every file is a CC0 / public domain sample from https://raw.pixls.us.
    Files already present with the right SHA-256 are skipped. A download is written
    to <name>.part and renamed only after its hash matches, so an interrupted or
    corrupt transfer never appears under the final name. Downloads run one at a
    time to be polite to the server. Exits 1 if any sample failed.
#>
[CmdletBinding()]
param(
    # Only those whose names start with one of these.
    [string[]] $Only
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue' # the progress bar slows large downloads badly

$Samples = @(
    @{ Name = 'Sony_ILCE-7M2_14bit-uncompressed.ARW'
       Sha256 = 'a37752f65c1fabb48178bfbe2a81f1e7dc705a3363652e984792527b43700ada'
       Url = 'https://raw.pixls.us/getfile.php/851/nice/Sony%20-%20ILCE-7M2%20-%2014bit%2014bit%20uncompressed%20%283:2%29.ARW' }
    @{ Name = 'Sony_ILCE-7M3_14bit-compressed.ARW'
       Sha256 = '250784580ea527442c09004417bb0eead484f2bf3ee8f9121a776ac65bb50d0f'
       Url = 'https://raw.pixls.us/getfile.php/2414/nice/Sony%20-%20ILCE-7M3%20-%2014bit%2014bit%20compressed%20%283:2%29.ARW' }
    @{ Name = 'Sony_ILCE-7M4_14bit-lossless.ARW'
       Sha256 = '851b43c2116c4139104a5036f83ac3b6a148789b2142214dd7192c13972b25b6'
       Url = 'https://raw.pixls.us/getfile.php/6929/nice/Sony%20-%20ILCE-7M4%20-%2014bit%20%284:3%29.ARW' }
    @{ Name = 'Sony_ILCE-7CM2_14bit-compressed.ARW'
       Sha256 = '3c1214b447b29fafd32b3a4c0a873362bcd516978037c77c31009bb598938fbc'
       Url = 'https://raw.pixls.us/getfile.php/6868/nice/Sony%20-%20ILCE-7CM2%20-%2014bit%20%283:2%29.ARW' }
    @{ Name = 'Sony_ILCE-6400_14bit-compressed.ARW'
       Sha256 = '339e7d83e030b31509ff201d4130a9bcede9945a12b07ec6a48a8b02cd499802'
       Url = 'https://raw.pixls.us/getfile.php/3151/nice/Sony%20-%20ILCE-6400%20-%2014bit%2014bit%20compressed%20%283:2%29.ARW' }
    @{ Name = 'Canon_EOS-5D-Mark-III_RAW.CR2'
       Sha256 = 'ec069b178b9383d80c72f8cdc1b79bd54ca451e7c20793b109d8ad73bef6bdf6'
       Url = 'https://raw.pixls.us/getfile.php/771/nice/Canon%20-%20EOS%205D%20Mark%20III.CR2' }
    @{ Name = 'Canon_EOS-5D-Mark-III_mRAW.CR2'
       Sha256 = 'bca87871cd91523e0ff4450a51a1a677de9241c3110b213b99198b9ed3751f66'
       Url = 'https://raw.pixls.us/getfile.php/772/nice/Canon%20-%20EOS%205D%20Mark%20III%20-%20sRAW1%20%28mRAW%29.CR2' }
    @{ Name = 'Canon_EOS-R50_RAW.CR3'
       Sha256 = '979d27717906ce0d7b66132a68eb01cf63d22388de1808239ee65991184540c5'
       Url = 'https://raw.pixls.us/getfile.php/6647/nice/Canon%20-%20EOS%20R50%20-%20RAW%20%283:2%29.CR3' }
    @{ Name = 'Canon_EOS-R50_CRAW.CR3'
       Sha256 = '38fc458f2f74d0cfa04afd0ce513b40797080079f0786bedbfc55c39cc28d7d8'
       Url = 'https://raw.pixls.us/getfile.php/6645/nice/Canon%20-%20EOS%20R50%20-%20CRAW%20%283:2%29.CR3' }
    @{ Name = 'Canon_EOS-300D_RAW.CRW'
       Sha256 = '47da16e1668af5500eea63cf42cf2992d9cb3d32180b8d786f17f1e2a57f39f4'
       Url = 'https://raw.pixls.us/getfile.php/1983/nice/Canon%20-%20EOS%20300D%20-%20RAW%20%283:2%29.crw' }
    @{ Name = 'Nikon_D750_14bit-lossless.NEF'
       Sha256 = 'f90deb2819863f5a6ca9913c255fdd83a94963f4284eb88df9d389da7a6c7665'
       Url = 'https://raw.pixls.us/getfile.php/898/nice/Nikon%20-%20D750%20-%2014bit%2014bit%20compressed%20%28Lossless%29%20%283:2%29.NEF' }
    @{ Name = 'Nikon_Z6_14bit-lossless.NEF'
       Sha256 = 'c079345fc93f53a4f0d322f8ddaae505f920c36015f25b58befccaa61db1af31'
       Url = 'https://raw.pixls.us/getfile.php/3582/nice/Nikon%20-%20Z%206%20-%2014bit%2014bit%20lossless%20compressed%20%283:2%29.NEF' }
    @{ Name = 'Nikon_Zf_HE-star.NEF'
       Sha256 = 'c888f109dc420e359853a2ce768d8a6274b8ba0109b2f5cb6e0c982981d5a624'
       Url = 'https://raw.pixls.us/getfile.php/6886/nice/Nikon%20-%20Z%20f%20-%208bit%208bit%20lossy%20compressed%20%283:2%29.NEF' }
    @{ Name = 'Fujifilm_X-T4_14bit-lossless-compressed.RAF'
       Sha256 = '07ea642656074834ffe5c661870a612ffa2e80fc1218a05166ee966bbe5f6fae'
       Url = 'https://raw.pixls.us/getfile.php/3914/nice/Fujifilm%20-%20X-T4%20-%2014bit%2014bit%20lossless%20compressed%20%283:2%29.RAF' }
    @{ Name = 'Fujifilm_X-T1_14bit-uncompressed.RAF'
       Sha256 = 'e994a1fd6e87e392432fe146a35b0b88584dc2bd50bee2c8c7e886ac2b59fcde'
       Url = 'https://raw.pixls.us/getfile.php/2421/nice/Fujifilm%20-%20X-T1%20-%2014bit%2014bit%20uncompressed%20%283:2%29.RAF' }
    @{ Name = 'Fujifilm_X-A5_14bit-uncompressed-bayer.RAF'
       Sha256 = '46daaf8c2b07f40bd01f737181d048a497bb0a87615a1fde65809fdd5de86bf1'
       Url = 'https://raw.pixls.us/getfile.php/2526/nice/Fujifilm%20-%20X-A5%20-%2014bit%2014bit%20uncompressed%20%283:2%29.RAF' }
    @{ Name = 'Panasonic_DC-S5M2_14bit.RW2'
       Sha256 = '53a171521a7f9af6910b4ab61c5a4a42de0cceb24166e15b07eee1e00675028f'
       Url = 'https://raw.pixls.us/getfile.php/7790/nice/Panasonic%20-%20DC-S5M2%20-%2014bit%20%283:2%29.RW2' }
    @{ Name = 'OM-System_OM-1_16bit.ORF'
       Sha256 = 'bf2eef6becc0851e48231617c3e2eac27a2cdb44c75b93035c561d837952c18b'
       Url = 'https://raw.pixls.us/getfile.php/5283/nice/OM%20System%20-%20OM-1%20-%2016bit%20%284:3%29.ORF' }
    @{ Name = 'Pentax_K-3-Mark-III_14bit.PEF'
       Sha256 = '29714bc4cc754a81d2ab154a4ecf1eb5fa125d3901b10f3bd88d731c674f69c4'
       Url = 'https://raw.pixls.us/getfile.php/5832/nice/Pentax%20-%20K-3%20Mark%20III%20-%2014bit%20%283:2%29.PEF' }
    @{ Name = 'Samsung_NX500_14bit-lossless.SRW'
       Sha256 = '8a3fac531057ab416fc92d4e09560840c7700388a4b566b685df178cd5be8213'
       Url = 'https://raw.pixls.us/getfile.php/3671/nice/Samsung%20-%20NX500%20-%2014bit%2014bit%20lossless%20compression%20%283:2%29.SRW' }
    @{ Name = 'Leica_M10_16bit-uncompressed.DNG'
       Sha256 = '26be5e06dfb53a2938dab3ca8f06024533a9c0dd0c652938f39eb48bc325f95e'
       Url = 'https://raw.pixls.us/getfile.php/1603/nice/Leica%20-%20M10%20-%2016bit%2016bit%20uncompressed%20%283:2%29.dng' }
    @{ Name = 'Google_Pixel-6-Pro_16bit.DNG'
       Sha256 = '3a859e917a91698a3e15ce3b3721a48a1fb1296873e0697d3bf7c2793297200d'
       Url = 'https://raw.pixls.us/getfile.php/5961/nice/Google%20-%20Pixel%206%20Pro%20-%2016bit%20%284:3%29.dng' }
    @{ Name = 'PhaseOne_P25plus_IIQ-L.IIQ'
       Sha256 = '0be8a86c490be74e50a31445aa7f147dfc65921cf8e3d46b7e0c2831b75908f4'
       Url = 'https://raw.pixls.us/getfile.php/7384/nice/Phase%20One%20-%20P25%2B%20-%20IIQ%20L%20%284:3%29.IIQ' }
    @{ Name = 'Sigma_SD15_3x2.X3F'
       Sha256 = 'e9bf8ca29bb9c533b764a4af7830bcf029ee6792323bad3e4179d0e5c29389c0'
       Url = 'https://raw.pixls.us/getfile.php/1863/nice/Sigma%20-%20SIGMA%20SD15%20-%203:2.X3F' }
)

if ($Only) {
    $Only = $Only -split ',' # other shells pass a list as one text
    $Samples = $Samples | Where-Object { $name = $_.Name; $Only | Where-Object { $name.StartsWith($_) } }
}

$dir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..' 'samples'))
New-Item -ItemType Directory -Force -Path $dir | Out-Null

function Test-Hash([string] $Path, [string] $Expected) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Expected
}

$failed = [Collections.Generic.List[string]]::new()
$downloaded = 0
$skipped = 0

foreach ($sample in $Samples) {
    $dest = Join-Path $dir $sample.Name
    $part = "$dest.part"
    try {
        if (Test-Path -LiteralPath $dest -PathType Leaf) {
            if (Test-Hash $dest $sample.Sha256) {
                Write-Host "skip  $($sample.Name)"
                $skipped++
                continue
            }
            Write-Warning "$($sample.Name): existing file has the wrong hash, fetching it again"
            Remove-Item -LiteralPath $dest -Force
        }

        Write-Host "get   $($sample.Name)"
        Invoke-WebRequest -Uri $sample.Url -OutFile $part -UserAgent 'raw-corpus-fetch/1.0' `
            -ConnectionTimeoutSeconds 30 -OperationTimeoutSeconds 120

        if (-not (Test-Hash $part $sample.Sha256)) {
            throw 'SHA-256 mismatch, download deleted'
        }
        Move-Item -LiteralPath $part -Destination $dest
        $downloaded++
    }
    catch {
        Write-Warning "$($sample.Name): $($_.Exception.Message)"
        $failed.Add($sample.Name)
    }
    finally {
        if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part -Force }
    }
}

Write-Host "`n$($Samples.Count) samples: $downloaded downloaded, $skipped already present, $($failed.Count) failed"
if ($failed.Count -gt 0) {
    Write-Host "Failed: $($failed -join ', ')"
    exit 1
}
exit 0
