$ErrorActionPreference='Stop'
Add-Type -AssemblyName PresentationCore
function Export-MenuPixels([string]$filename,[int]$width,[int]$height,[string]$output) {
    $image=[Windows.Media.Imaging.BitmapImage]::new()
    $image.BeginInit()
    $image.CacheOption='OnLoad'
    $image.DecodePixelWidth=$width
    $image.DecodePixelHeight=$height
    $image.UriSource=[uri](Join-Path $PSScriptRoot $filename)
    $image.EndInit()
    $pixels=[Windows.Media.Imaging.FormatConvertedBitmap]::new($image,[Windows.Media.PixelFormats]::Bgra32,$null,0)
    $bytes=[byte[]]::new($width*$height*4)
    $pixels.CopyPixels($bytes,$width*4,0)
    [IO.File]::WriteAllBytes((Join-Path $PSScriptRoot $output),$bytes)
}
Export-MenuPixels 'sunset.png' 640 400 'sunset.bgra'
Export-MenuPixels 'sunset-mark.png' 96 96 'mark.bgra'
