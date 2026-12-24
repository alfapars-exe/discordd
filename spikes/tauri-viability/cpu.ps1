param([Parameter(Mandatory)][string]$TrialProfile, [int]$Seconds = 8)
function Get-Trial { Get-CimInstance Win32_Process -Filter "Name='hichat-tauri-viability.exe' OR Name='msedgewebview2.exe'" |
  Where-Object { $_.Name -eq 'hichat-tauri-viability.exe' -or $_.CommandLine.Contains($TrialProfile) } }
function Get-Cpu($rows) { ($rows | ForEach-Object { ($_.KernelModeTime + $_.UserModeTime) / 1e7 } | Measure-Object -Sum).Sum }
$t = Get-Date; $a = Get-Trial; $x = Get-Cpu $a; Start-Sleep $Seconds
$b = Get-Trial; $y = Get-Cpu $b; $d = ((Get-Date) - $t).TotalSeconds
"cpu cores used: {0:N2}, private MB: {1:N0}" -f (($y - $x) / $d), (($b | Measure-Object PrivatePageCount -Sum).Sum / 1MB)
