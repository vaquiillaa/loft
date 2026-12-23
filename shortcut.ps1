# Puts Loft in the Start menu, so it can be opened with the Windows key.
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'Loft.lnk'
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
$s.TargetPath = Join-Path $PSScriptRoot 'Loft.exe'
$s.WorkingDirectory = $PSScriptRoot
$s.Save()
Write-Output "Start menu: $(Test-Path $link)"
