# Dump full responses for a key sequence from a given pipe (C++ or Rust).
param(
    [string]$Pipe = "WeaselNamedPipeRS",
    [string]$User = $env:USERNAME,
    [string]$Out = "dump.txt"
)

$ErrorActionPreference = "Stop"
$target = "$User\$Pipe"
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

$lines = New-Object System.Collections.Generic.List[string]
$r = Invoke-Transact $client 0x8002 0 0
$sid = $r.result
$lines.Add("SID=$sid")
$keys = @(0x6B, 0x68, 0x6C, 0x67, 0x20)
$step = 0
foreach ($kc in $keys) {
    $step++
    $r = Invoke-Transact $client 0x8004 ([uint32]$kc) $sid
    $lines.Add(("=== KEY {0} 0x{1:X2} handled={2} ===" -f $step, $kc, $r.result))
    foreach ($bl in ($r.body -split "`n")) { $lines.Add($bl) }
}
Invoke-Transact $client 0x8003 0 $sid | Out-Null
$client.Close()
[System.IO.File]::WriteAllLines($Out, $lines, [System.Text.Encoding]::UTF8)
Write-Host "dumped $($lines.Count) lines to $Out"
