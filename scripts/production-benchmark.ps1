# PowerShell 7. Work on a disposable project COPY with its relative media.
param([Parameter(Mandatory)][string]$Project,[Parameter(Mandatory)][string]$Exe,[switch]$Baseline,[switch]$ShowCues)
$ErrorActionPreference = 'Stop'
$start = [System.Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Exe).Path)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.StandardOutputEncoding = [Text.Encoding]::UTF8
foreach ($arg in @('serve','--project',(Resolve-Path -LiteralPath $Project).Path)) { $start.ArgumentList.Add($arg) }
$server = [System.Diagnostics.Process]::Start($start)
$calls=0
function Invoke-ProductionTool($name,$a){
    $script:calls++
    $rpc=@{jsonrpc='2.0';id=$script:calls;method='tools/call';params=@{name=$name;arguments=$a}}
    $server.StandardInput.WriteLine(($rpc|ConvertTo-Json -Depth 15 -Compress))
    $line=$server.StandardOutput.ReadLineAsync().WaitAsync([TimeSpan]::FromMinutes(10)).GetAwaiter().GetResult()
    if (!$line) { throw 'MCP process ended before responding' }
    $reply=$line | ConvertFrom-Json -AsHashtable -Depth 100
    if ($reply.error) { throw ($reply.error|ConvertTo-Json) }
    $body=$reply.result.content[0].text
    if ($reply.result.isError) {throw $body}
    return $body|ConvertFrom-Json -AsHashtable -Depth 100
}
try {
    $options=@{range='song';format='float32';musical_review=$true;stem_scope='tracks';stem_render_mode='full_graph'}
    $runs=if($Baseline){@('baseline')}else{@('cold','warm','fresh')}
    foreach ($mode in $runs){
        $calls=0
        $timer=[Diagnostics.Stopwatch]::StartNew()
        $server.Refresh()
        $cpu=$server.TotalProcessorTime.TotalSeconds
        if($Baseline){
            $report=Invoke-ProductionTool 'bounce_and_analyze' $options
            $status=@{status=$report.stem_coverage.status}
        }else{
            $options.action='start'
            $options.fresh=$mode -eq 'fresh'
            $job=Invoke-ProductionTool 'analysis_job' $options
            $delay=50
            do {
                Start-Sleep -Milliseconds $delay
                $status=Invoke-ProductionTool 'analysis_job' @{action='status';job_id=$job.job_id}
                $delay=[Math]::Min(2000,$delay*2)
                if ($timer.Elapsed.TotalMinutes -gt 30){throw 'Job exceeded 30 minutes'}
            }while($status.status -eq 'pending')
            if($status.status -ne 'complete'){throw ($status|ConvertTo-Json)}
            $result=Invoke-ProductionTool 'analysis_job' @{action='result';job_id=$job.job_id}
            if($result.status -ne 'complete'){throw 'Result was invalidated'}
            $report=$result.report
        }
        $server.Refresh()
        $seconds=$timer.Elapsed.TotalSeconds
        $cpu=$server.TotalProcessorTime.TotalSeconds-$cpu
        $coverage=$report.stem_coverage
        if ($ShowCues -and $mode -eq 'cold') {
            $report.musical_review.production.findings | ForEach-Object {
                [ordered]@{cue=$_.type;tracks=$_.tracks;seconds=$_.start_seconds;end=$_.end_seconds;band=$_.frequency_hz;evidence=$_.evidence} | ConvertTo-Json -Depth 8 -Compress
            }
        }
        $fingerprint=($report|ConvertTo-Json -Depth 100 -Compress)
        if ($mode -eq 'cold'){$expected=$fingerprint}
        if ($mode -in 'warm','fresh' -and $fingerprint -cne $expected){throw 'Full-graph reports differ'}
        if (!$Baseline -and ($report.partial -or $coverage.measured -ne $coverage.eligible -or $status.cache_hit -ne ($mode -eq 'warm'))){throw 'Unexpected coverage or cache state'}
        [ordered]@{run=$mode;status=$status.status;eligible=$coverage.eligible;measured=$coverage.measured;partial=$report.partial;seconds=$seconds;worker_seconds=$status.elapsed_seconds;peak_working_set_mib=$server.PeakWorkingSet64/1MB;cpu_seconds=$cpu;cpu_core_percent=100*$cpu/$seconds;calls_including_polls=$calls;cache_hit=$status.cache_hit;findings=$report.musical_review.production.total;peak=$report.mix.peak_dbfs;lufs=$report.mix.integrated_lufs}|ConvertTo-Json -Compress
    }
}finally{
    # Preserve the actual RPC error if the worker already closed its pipe.
    if (!$server.HasExited) {
        try { $server.StandardInput.Close() } catch [System.IO.IOException] {}
    }
    if (!$server.WaitForExit(5000)){$server.Kill($true)}
    $server.Dispose()
}
