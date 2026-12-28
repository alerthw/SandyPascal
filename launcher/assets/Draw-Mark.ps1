# Draw the original SP mark in logical 256-unit coordinates, at each shell size.
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Drawing
function Get-MarkColor([string]$hex){[Drawing.ColorTranslator]::FromHtml("#$hex")}
function New-MarkGradient([string]$top,[string]$bottom,[int]$y,[int]$height){
    [Drawing.Drawing2D.LinearGradientBrush]::new([Drawing.Rectangle]::new(0,$y,256,$height),(Get-MarkColor $top),(Get-MarkColor $bottom),90.0)
}
function New-MarkLayer([int]$size){
  $b=[Drawing.Bitmap]::new($size,$size)
  $g=[Drawing.Graphics]::FromImage($b)
  $g.SmoothingMode='AntiAlias'
  $g.ScaleTransform($size/256.0,$size/256.0)
  $path=[Drawing.Drawing2D.GraphicsPath]::new()
  $path.AddArc(0,0,108,108,180,90); $path.AddArc(148,0,108,108,270,90)
  $path.AddArc(148,148,108,108,0,90);$path.AddArc(0,148,108,108,90,90);$path.CloseFigure()
  $night=New-MarkGradient '47225D' '150D29' 0 257
  $g.FillPath($night,$path)
  $sun=New-MarkGradient 'FFE690' 'FF457D' 26 86
  $g.FillEllipse($sun,67,29,122,122)
  $g.FillRectangle($night,0,88,256,153)
  $g.FillRectangle($night,0,75,256,5)
  $g.FillRectangle($night,0,62,256,3)
  $letters=New-MarkGradient 'FFFFFF' 'FFBBDE' 95 89
  $pink=New-MarkGradient 'FF866F' 'EB238C' 187 36
  $s=[Drawing.Drawing2D.GraphicsPath]::new()
  $s.AddLines([Drawing.Point[]]@('129,98','61,98','43,112','37,137','48,148','92,148','89,160','32,160','26,181','96,181','112,168','119,141','108,130','64,130','67,119','123,119'|ForEach-Object {[Drawing.PointConverter]::new().ConvertFromInvariantString($_)}))
  $s.CloseFigure()
  $s.AddLines([Drawing.Point[]]@('139,98','212,98','224,111','215,148','196,161','148,161','143,181','117,181'|ForEach-Object {[Drawing.PointConverter]::new().ConvertFromInvariantString($_)}))
  $s.CloseFigure()
  $s.AddLines([Drawing.Point[]]@('159,119','196,119','191,140','153,140'|ForEach-Object {[Drawing.PointConverter]::new().ConvertFromInvariantString($_)}))
  $s.CloseFigure()
  $g.FillPath($letters,$s)
  $g.FillRectangle($pink,59,193,139,8)
  $g.FillRectangle($pink,81,210,95,6)
  $out=[IO.MemoryStream]::new()
  $b.Save($out,[Drawing.Imaging.ImageFormat]::Png)
  $data=$out.ToArray()
  foreach($d in @($out,$g,$b,$path,$night,$sun,$letters,$pink,$s)){$d.Dispose()}
  return ,$data
}
$sizes=@(16,20,24,32,40,48,64,128,256)
$buf=[IO.MemoryStream]::new()
$writer=[IO.BinaryWriter]::new($buf)
$writer.Write([uint16]0);$writer.Write([uint16]1);$writer.Write([uint16]$sizes.Count)
$offset=6+16*$sizes.Count
$layers=@()
foreach($size in $sizes){
  $png=New-MarkLayer $size
  $layers+=,$png
  $writer.Write([byte]($size%256));$writer.Write([byte]($size%256))
  $writer.Write([uint16]0);$writer.Write([uint16]1);$writer.Write([uint16]32)
  $writer.Write([uint32]$png.Length);$writer.Write([uint32]$offset)
  $offset+=$png.Length
}
foreach($layer in $layers){$writer.Write($layer)}
$writer.Flush()
[IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'icon.ico'),$buf.ToArray())
[IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'sunset-mark.png'),$layers[-1])
$writer.Dispose();$buf.Dispose()
