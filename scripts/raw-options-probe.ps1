$ErrorActionPreference = 'Stop'
$host4 = $args[0]
$port = [int]$args[1]
$crlf = [char]13 + [char]10
$request = 'OPTIONS * RTSP/1.0' + $crlf + 'CSeq: 1' + $crlf + 'User-Agent: AirPlay/347.1' + $crlf + $crlf
$client = New-Object System.Net.Sockets.TcpClient
$client.Connect($host4, $port)
$stream = $client.GetStream()
$stream.ReadTimeout = 30000
$bytes = [Text.Encoding]::ASCII.GetBytes($request)
$stream.Write($bytes, 0, $bytes.Length)
$stream.Flush()
$buffer = New-Object byte[] 8192
$sw = [Diagnostics.Stopwatch]::StartNew()
try {
  $n = $stream.Read($buffer, 0, 8192)
  Write-Output ("answered after {0} ms, {1} bytes" -f $sw.ElapsedMilliseconds, $n)
  Write-Output ([Text.Encoding]::ASCII.GetString($buffer, 0, $n))
} catch {
  Write-Output ("no answer after {0} ms: {1}" -f $sw.ElapsedMilliseconds, $_.Exception.Message)
}
$client.Close()
