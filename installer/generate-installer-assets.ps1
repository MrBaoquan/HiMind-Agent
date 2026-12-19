param(
    [string]$OutputDirectory = (Join-Path $PSScriptRoot "generated")
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$outputPath = [System.IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $outputPath | Out-Null
$brandIconPath = Join-Path $PSScriptRoot "..\icons\himind-app.png"
$script:BrandIcon = [System.Drawing.Image]::FromFile([System.IO.Path]::GetFullPath($brandIconPath))

function Draw-AgentMark {
    param(
        [System.Drawing.Graphics]$Graphics,
        [float]$X,
        [float]$Y,
        [float]$Size
    )

    $Graphics.DrawImage($script:BrandIcon, $X, $Y, $Size, $Size)
}

function New-InstallerBitmap {
    param(
        [int]$Width,
        [int]$Height,
        [string]$Path,
        [scriptblock]$Draw
    )

    $bitmap = [System.Drawing.Bitmap]::new($Width, $Height, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
        & $Draw $graphics
        $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Bmp)
    } finally {
        $graphics.Dispose()
        $bitmap.Dispose()
    }
}

$welcomePath = Join-Path $outputPath "installer-welcome.bmp"
$headerPath = Join-Path $outputPath "installer-header.bmp"
try {
    New-InstallerBitmap -Width 164 -Height 314 -Path $welcomePath -Draw {
        param($graphics)
        $graphics.Clear([System.Drawing.ColorTranslator]::FromHtml("#F3F5FF"))
        Draw-AgentMark -Graphics $graphics -X 46 -Y 60 -Size 72
        $name = [System.Drawing.Font]::new("Segoe UI", 16, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
        $motto = [System.Drawing.Font]::new("Microsoft YaHei UI", 13, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
        $ink = [System.Drawing.SolidBrush]::new([System.Drawing.ColorTranslator]::FromHtml("#162131"))
        $blue = [System.Drawing.SolidBrush]::new([System.Drawing.ColorTranslator]::FromHtml("#344AD4"))
        $center = [System.Drawing.StringFormat]::new()
        try {
            $center.Alignment = [System.Drawing.StringAlignment]::Center
            $graphics.DrawString("HiMind Agent", $name, $ink, 82, 148, $center)
            $graphics.DrawString("独立思考，共同成事。", $motto, $blue, 82, 185, $center)
        } finally {
            $name.Dispose()
            $motto.Dispose()
            $ink.Dispose()
            $blue.Dispose()
            $center.Dispose()
        }
    }
    New-InstallerBitmap -Width 150 -Height 57 -Path $headerPath -Draw {
        param($graphics)
        $graphics.Clear([System.Drawing.Color]::White)
        $lockup = [System.Drawing.Image]::FromFile((Join-Path $PSScriptRoot '..\frontend\public\brand\himind-lockup-horizontal.png'))
        try { $graphics.DrawImage($lockup, 10, 18, 130, 21) } finally { $lockup.Dispose() }
    }
} finally {
    $script:BrandIcon.Dispose()
}

# Preserve the hand-tuned small glyphs embedded in the application icon.
$iconSizes = @(16, 18, 20, 24, 32, 40, 48, 64, 96, 128, 256)
$iconPath = Join-Path $outputPath "himind-agent.ico"
Copy-Item -LiteralPath (Join-Path $PSScriptRoot '..\icons\icon.ico') -Destination $iconPath -Force

# Fail the release build if the shortcut icon is not a real multi-size ICO.
# Windows Explorer may display a generic white icon for a malformed ICO while
# NSIS still accepts it, so this is a packaging gate rather than a cosmetic
# check. Keep the parser dependency-free and verify every PNG payload is fully
# inside the file.
$iconBytes = [IO.File]::ReadAllBytes($iconPath)
if ($iconBytes.Length -lt 6 -or [BitConverter]::ToUInt16($iconBytes, 0) -ne 0 -or [BitConverter]::ToUInt16($iconBytes, 2) -ne 1) {
    throw "Generated installer icon has an invalid ICO header."
}
$entryCount = [BitConverter]::ToUInt16($iconBytes, 4)
if ($entryCount -ne $iconSizes.Count) { throw "Generated installer icon entry count is invalid." }
for ($index = 0; $index -lt $entryCount; $index++) {
    $offset = 6 + (16 * $index)
    $width = [int]$iconBytes[$offset]
    if ($width -eq 0) { $width = 256 }
    $height = [int]$iconBytes[$offset + 1]
    if ($height -eq 0) { $height = 256 }
    $payloadSize = [BitConverter]::ToUInt32($iconBytes, $offset + 8)
    $payloadOffset = [BitConverter]::ToUInt32($iconBytes, $offset + 12)
    if ($width -ne $iconSizes[$index] -or $width -ne $height -or $payloadOffset + $payloadSize -gt $iconBytes.Length) {
        throw "Generated installer icon contains an invalid image entry ($width x $height)."
    }
    if ($iconBytes[$payloadOffset] -ne 0x89 -or $iconBytes[$payloadOffset + 1] -ne 0x50 -or $iconBytes[$payloadOffset + 2] -ne 0x4E -or $iconBytes[$payloadOffset + 3] -ne 0x47) {
        throw "Generated installer icon entry $width x $height is not a PNG payload."
    }
}

Write-Host "Installer assets generated: $outputPath"
