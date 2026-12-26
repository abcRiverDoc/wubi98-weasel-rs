# Rust server shadow IPC probe (PowerShell only; Git Bash cannot see named pipes)
param(
    [string]$Pipe = "WeaselNamedPipeRS",
    [string]$User = $env:USERNAME
)

$ErrorActionPreference = "Stop"
$target = "$User\$Pipe"
Write-Host "=== Rust server shadow probe: \\.\pipe\$target ==="

$client = New-Object System.IO.Pipes.NamedPipeClientStream(".", $target, [System.IO.Pipes.PipeDirection]::InOut, [System.IO.Pipes.PipeOptions]::None)
$client.Connect(3000)

function Invoke-Transact {
    param($c, [uint32]$msg, [uint32]$wp, [uint32]$lp)
    $req = New-Object byte[] 12
    [BitConverter]::GetBytes($msg).CopyTo($req, 0)
    [BitConverter]::GetBytes($wp).CopyTo($req, 4)
    [BitConverter]::GetBytes($lp).CopyTo($req, 8)
    $c.Write($req, 0, 12)
    $c.Flush()
    $resp = New-Object byte[] 65536
    $n = $c.Read($resp, 0, $resp.Length)
    $result = [BitConverter]::ToUInt32($resp, 0)
    $body = ""
    if ($n -gt 4) { $body = [System.Text.Encoding]::Unicode.GetString($resp, 4, $n - 4) }
    return @{ result = $result; body = $body; len = $n }
}

$r = Invoke-Transact $client 0x8001 0 0
Write-Host "ECHO result=$($r.result) len=$($r.len)"

$r = Invoke-Transact $client 0x8002 0 0
$sid = $r.result
Write-Host "START_SESSION sid=$sid"
if ($sid -eq 0) { Write-Host "FAIL: session id = 0"; $client.Close(); exit 2 }

$keys = @(0x6B, 0x68, 0x6C, 0x67, 0x20)
$step = 0
foreach ($kc in $keys) {
    $step++
    $r = Invoke-Transact $client 0x8004 ([uint32]$kc) $sid
    $lines = $r.body -split "`n"
    $commit = ($lines | Where-Object { $_ -like "commit=*" }) -join " | "
    $preedit = ($lines | Where-Object { $_ -like "ctx.preedit=*" }) -join " | "
    $hasCand = if ($r.body -like "*ctx.cand=*") { "YES" } else { "no" }
    $action = ($lines | Where-Object { $_ -like "action=*" }) -join " | "
    Write-Host ("key{0} 0x{1:X2} handled={2} {3} {4} cand={5}" -f $step, $kc, $r.result, $action, $preedit, $hasCand)
    if ($commit) { Write-Host "  COMMIT: $commit" }
}

$r = Invoke-Transact $client 0x8003 0 $sid
Write-Host "END_SESSION result=$($r.result)"
$client.Close()
Write-Host "=== probe done ==="
