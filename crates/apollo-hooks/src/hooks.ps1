# What hooks.sh does, on a computer with Windows: the same jobs with the same answers.
# The job and its arguments come as arguments, or as JSON in APOLLO_ARGS, where every text is safe.
# This text itself comes in a variable of whoever runs it, or from its file. The number is that of
# hooks.sh.
$VERSION = 3
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$utf8 = New-Object System.Text.UTF8Encoding $false
$OutputEncoding = $utf8
# Else what this writes to a program can begin with a byte order mark.
try { [Console]::OutputEncoding = $utf8; [Console]::InputEncoding = $utf8 } catch {}

$words = if ($APOLLO_ARGS) { $APOLLO_ARGS } else { $env:APOLLO_ARGS }
$job, $rest = if ($args.Count) { $args } else { ConvertFrom-Json $words | ForEach-Object { $_ } }
# Without any it is nothing, which would count as one.
$rest = @($rest | Where-Object { $null -ne $_ })
$script = $APOLLO_SCRIPT
Remove-Item Env:APOLLO_ARGS -ErrorAction SilentlyContinue
# A path that does not depend on the folder that is open.
$WHOLE = '^([a-z]:[\\/]|\\\\)'
$state = if ($env:XDG_STATE_HOME -match $WHOLE) { $env:XDG_STATE_HOME } else { $env:LOCALAPPDATA }
$base = Join-Path $state 'apollo.hooks'
$session = if ($env:APC_SESSION) { $env:APC_SESSION } else { 'default' }
$here = Join-Path (Join-Path $base 'sessions') $session
$runs = Join-Path $here 'runs'
# A file for each run that goes on, with its number as the name: from the moment when somebody has the
# number until the end.
$going = Join-Path $here 'going'
# A file for each hook that began, with the number of its run: so none begins twice.
$marks = Join-Path $here 'once'
# The hooks of each client, as `Table` writes them.
$tables = Join-Path $here 'tables'
$MOST = 32
$KEPT = 200
$TIDY = 16
$OUTPUT = 65537
# So long after core began, in milliseconds, a program from before can still be one that a stop ends.
$ENDING = 10000
# Windows would take a program from the folder that is open before one from PATH, and that folder
# can be a project of anybody. This is for what the programs start, and `Find` for what this starts.
$env:NoDefaultCurrentDirectoryInExePath = '1'
# The whole path of a program. A folder of PATH that does not begin with a drive or a computer is
# one in the folder that is open.
function Find($name) {
    $ends = @("$env:PATHEXT".Split(';') | Where-Object { $_ })
    if ($ends -contains [System.IO.Path]::GetExtension($name)) { $ends = @('') + $ends }
    foreach ($folder in "$env:PATH".Split(';')) {
        $folder = $folder.Trim().Trim('"')
        if ($folder -notmatch $WHOLE) { continue }
        foreach ($end in $ends) {
            $file = $folder.TrimEnd('\', '/') + '\' + $name + $end
            if ([System.IO.File]::Exists($file)) { return $file }
        }
    }
}
# The same as `LOAD` in jobs.rs: it runs a script that comes after a line with its words.
$LOAD = '$APOLLO_ARGS, $APOLLO_SCRIPT = (New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8)).ReadToEnd() -split [char]10, 2; & ([scriptblock]::Create($APOLLO_SCRIPT))'
$cmd = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
# The one that runs this.
$powershell = (Get-Process -Id $PID).Path

# Core puts itself there on other machines, and not every PATH has that folder. Another program can
# be called `apc`, so that name is the last, and it has to say who it is.
$env:PATH += ";$env:LOCALAPPDATA\Programs\apollo-core"
$core = Find 'apollo-core'
if (-not $core -and ($found = Find 'apc')) {
    $said = try { & $found --version 2>$null | Select-Object -First 1 } catch {}
    if ("$said" -like 'apollo-core *') { $core = $found }
}
# Without it, what asks core says so.
if (-not $core) { $core = "$env:LOCALAPPDATA\Programs\apollo-core\apollo-core.exe" }

function Fail($why) { [Console]::Error.WriteLine($why); exit 1 }
function Folder($path) { [void][System.IO.Directory]::CreateDirectory($path) }
function Put($path, $text) { [System.IO.File]::WriteAllText($path, $text, $utf8) }
# What is in a folder, and nothing when it is not there. The commands of PowerShell would read a path
# with brackets as a pattern, and could take another one.
function Files($folder) { try { ([System.IO.DirectoryInfo]$folder).GetFiles() } catch {} }
function Folders($folder) { try { ([System.IO.DirectoryInfo]$folder).GetDirectories() } catch {} }
# Removes a file, or a folder with all in it, if it can.
function Drop($path) {
    try { if ([System.IO.Directory]::Exists($path)) { [System.IO.Directory]::Delete($path, $true) } else { [System.IO.File]::Delete($path) } } catch {}
}
# The lines of a file that somebody else can write or remove at this moment.
function Lines($path) {
    try { $file = New-Object System.IO.FileStream $path, 'Open', 'Read', 'ReadWrite, Delete' } catch { return }
    $reader = New-Object System.IO.StreamReader $file, $utf8
    try { while ($null -ne ($line = $reader.ReadLine())) { $line } } finally { $reader.Dispose() }
}
function Line($path) {
    $line = @(Lines $path)[0]
    if ($line) { $line } else { '-' }
}
function Now { [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() }

$stdout = [Console]::OpenStandardOutput()
function Say($text) { Raw $utf8.GetBytes("$text`n") }
function Raw([byte[]]$bytes) { $stdout.Write($bytes, 0, $bytes.Length); $stdout.Flush() }
# The first bytes of the first of these files that is there. Somebody can still write to it.
function Bytes([string[]]$paths) {
    $file = $null
    foreach ($path in $paths) {
        try { $file = New-Object System.IO.FileStream $path, 'Open', 'Read', 'ReadWrite, Delete'; break } catch {}
    }
    if (-not $file) { return , [byte[]]@() }
    try {
        $size = [int][Math]::Min($file.Length, $OUTPUT)
        $bytes = New-Object byte[] $size
        $at = 0
        while ($at -lt $size) {
            $read = $file.Read($bytes, $at, $size - $at)
            if ($read -le 0) { break }
            $at += $read
        }
        return , $bytes
    } finally { $file.Dispose() }
}

# The version of the newest script that a client put here.
function Newest {
    $all = Files $base | ForEach-Object { if ($_.Name -match '^hooks-(\d+)\.ps1$') { [int]$Matches[1] } }
    [int](@($all) + 0 | Measure-Object -Maximum).Maximum
}
# Without any another client that left has just removed it. The next job puts this one back.
function Newest-Or-This { $now = Newest; if ($now) { $now } else { $VERSION } }
function Script-File { Join-Path $base "hooks-$(Newest-Or-This).ps1" }
function Settle {
    if (-not $script -or (Newest) -ge $VERSION) { return }
    # Another client that leaves can remove the folder at this moment, so it is made again.
    for ($try = 1; $true; $try++) {
        try { Settle-Once; break } catch { if ($try -ge 10) { throw } }
        Start-Sleep -Milliseconds 100
    }
    foreach ($file in Files $base) {
        if ($file.Name -match '^hooks-(\d+)\.ps1$' -and [int]$Matches[1] -lt $VERSION) { Drop $file.FullName }
    }
}
function Settle-Once {
    Folder $base
    $stand = "@echo apollo is not on this computer: plugins here use apc 1>&2`r`n@exit /b 127`r`n"
    foreach ($file in @('apollo.cmd', $stand), @("hooks-$VERSION.ps1", $script)) {
        $to = Join-Path $base $file[0]
        $lines = ($file[1] -replace "`r").TrimEnd("`n")
        if ((@(Lines $to) -join "`n") -eq $lines) { continue }
        Put "$base\new.$PID" $file[1]
        # Another process can put the same there at this moment.
        try {
            if ([System.IO.File]::Exists($to)) {
                [System.IO.File]::Replace("$base\new.$PID", $to, [NullString]::Value)
            } else { [System.IO.File]::Move("$base\new.$PID", $to) }
        } catch {
            Drop "$base\new.$PID"
            if (-not [System.IO.File]::Exists($to)) { throw }
        }
    }
}

# Nothing for a process of somebody else, who can have the number of one that is gone.
function Began-At($process) { try { "$($process.StartTime.ToUniversalTime().Ticks)" } catch {} }
function GoesOn($run) {
    if ([System.IO.File]::Exists("$run\code")) { return $false }
    $id, $since = Lines "$run\pid"
    if ($since) {
        $process = Get-Process -Id $id -ErrorAction SilentlyContinue
        return $process -and (Began-At $process) -eq $since
    }
    # It is just starting, for a minute at most, and may have no folder yet. The time of a file that is
    # not there is long ago.
    $at = if ([System.IO.Directory]::Exists($run)) { $run } else {
        $its = Split-Path -Parent (Split-Path -Parent $run)
        "$its\going\$([System.IO.Path]::GetFileName($run))"
    }
    ([DateTime]::UtcNow - [System.IO.Directory]::GetLastWriteTimeUtc($at)).TotalSeconds -lt 60
}
function Numbers {
    # There can be thousands, for which a pipeline takes seconds.
    $all = [long[]]@(foreach ($folder in Folders $runs) { if ($folder.Name -match '^\d+$') { $folder.Name } })
    [array]::Sort($all)
    [array]::Reverse($all)
    $all
}

# A word as Windows programs read it from their command line.
function Quoted($word) {
    if ($word -and $word -notmatch '[\s"]') { return $word }
    '"' + (($word -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
}
# The same for a script of cmd, which reads its line as code: every word is in quotes, and a
# percent sign can't begin a variable.
function Quoted-For-Cmd($word) {
    if ($word -match '[\r\n\0]') { throw 'a script can not get an argument with several lines' }
    $word = ($word -replace '(\\*)"', '$1$1""') -replace '(\\+)$', '$1$1'
    '"' + $word.Replace('%', '%%cd:~,%') + '"'
}
# Starts a program of a plugin, with what it prints until `Drain`.
function Begin($root, [string[]]$argv) {
    $program = $argv[0]
    if ($program -match '^([a-z]:)?[\\/]') { $at = '' }
    elseif ($program -match '[\\/]' -or [System.IO.File]::Exists((Join-Path $root $program))) { $at = "$root\" }
    else {
        $program = Find $program
        if (-not $program) { throw "there is no program $($argv[0])" }
    }
    if ($null -ne $at) { $program = [System.IO.Path]::GetFullPath($at + $program) }
    $words = @($argv | Select-Object -Skip 1)
    $info = New-Object System.Diagnostics.ProcessStartInfo
    if ($program -match '\.(cmd|bat)$') {
        $info.FileName = $cmd
        $line = @($program) + $words | ForEach-Object { Quoted-For-Cmd $_ }
        $info.Arguments = '/e:ON /v:OFF /d /c "' + ($line -join ' ') + '"'
    } else {
        $info.FileName = $program
        $info.Arguments = ($words | ForEach-Object { Quoted $_ }) -join ' '
    }
    $info.WorkingDirectory = $root
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $info.RedirectStandardOutput = $info.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($info)
    $process.StandardInput.Close()
    foreach ($from in $process.StandardOutput.BaseStream, $process.StandardError.BaseStream) {
        $buffer = New-Object byte[] 8192
        @{ from = $from; buffer = $buffer; task = $from.ReadAsync($buffer, 0, 8192) }
    }
    $process
}
# Reads both outputs until the program ended, and up to a second longer. The first bytes go to the
# files. Without a program it reads on until all is closed, and keeps nothing.
function Drain($outputs, $process, $files) {
    $left = $OUTPUT, $OUTPUT; $until = $null
    while ($true) {
        $open = @(0, 1 | Where-Object { $outputs[$_].task })
        if (-not $open.Count) { if ($process) { $process.WaitForExit() }; return }
        if ($process -and $process.HasExited) {
            if (-not $until) { $until = (Get-Date).AddSeconds(1) }
            if ((Get-Date) -ge $until) { return }
        }
        $tasks = [System.Threading.Tasks.Task[]]@($open | ForEach-Object { $outputs[$_].task })
        $at = [System.Threading.Tasks.Task]::WaitAny($tasks, 100)
        if ($at -lt 0) { continue }
        $at = $open[$at]; $one = $outputs[$at]
        $read = if ($one.task.IsFaulted) { 0 } else { $one.task.Result }
        if ($read -le 0) { $one.task = $null; continue }
        $keep = [Math]::Min($read, $left[$at])
        if ($process -and $keep) { $files[$at].Write($one.buffer, 0, $keep); $left[$at] -= $keep }
        $one.task = $one.from.ReadAsync($one.buffer, 0, 8192)
    }
}
# Runs a program of a plugin. Gives its exit code and its outputs, which can still be open.
function Run($root, [string[]]$argv, $out, $err) {
    $files = @($out, $err) | ForEach-Object {
        New-Object System.IO.FileStream $_, 'Create', 'Write', 'ReadWrite, Delete', 1
    }
    try {
        try { $begun = @(Begin $root $argv) } catch {
            $why = $utf8.GetBytes("$($_.Exception.Message)`n")
            $files[1].Write($why, 0, $why.Length)
            return @{ code = 127; outputs = @() }
        }
        Drain $begun[0, 1] $begun[2] $files
        @{ code = $begun[2].ExitCode; outputs = $begun[0, 1] }
    } finally { $files | ForEach-Object Dispose }
}

# This file as a process that goes on alone, with these arguments and more variables. Started
# through the shell of Windows it does not hold the output of this one, whose reader waits for the
# end of all that do. It takes the variables from this process.
function Apart($arguments, $variables) {
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $powershell
    $file = Quoted (Script-File)
    $info.Arguments = "-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $file"
    $info.UseShellExecute = $true
    $info.WindowStyle = 'Hidden'
    $before = @{}
    try {
        foreach ($name in @($variables.Keys) + 'APOLLO_ARGS') {
            $before[$name] = [Environment]::GetEnvironmentVariable($name)
            $value = if ($name -eq 'APOLLO_ARGS') { ConvertTo-Json -Compress @($arguments) }
                elseif ($null -eq $variables[$name]) { [NullString]::Value } else { "$($variables[$name])" }
            [Environment]::SetEnvironmentVariable($name, $value)
        }
        [System.Diagnostics.Process]::Start($info)
    } finally {
        foreach ($name in $before.Keys) {
            $value = if ($null -eq $before[$name]) { [NullString]::Value } else { $before[$name] }
            [Environment]::SetEnvironmentVariable($name, $value)
        }
    }
}

function Began($once) {
    $first = Line (Join-Path $marks $once)
    if ($first -eq '-') { return }
    $word = if ((Line "$runs\$first\code") -eq 'limit') { 'limit' } else { 'started' }
    $at = Line "$runs\$first\started"
    if ($at -eq '-') { $at = Now }
    "$word $first $at"
}
# Forgets what ran more than 30 days ago, in every session, all but the last runs of each plugin here,
# and marks whose run is gone.
function Forget {
    $long = (Get-Date).AddDays(-30)
    foreach ($one in Folders (Join-Path $base 'sessions')) {
        foreach ($run in Folders "$($one.FullName)\runs") {
            if ($run.LastWriteTime -lt $long -and -not (GoesOn $run.FullName)) { Drop $run.FullName }
        }
    }
    $same = New-Object 'System.Collections.Generic.Dictionary[string,int]'
    foreach ($number in Numbers) {
        $old = "$runs\$number"
        $its = Line "$old\plugin"
        $count = 0
        [void]$same.TryGetValue($its, [ref]$count)
        $same[$its] = $count + 1
        if ($count -ge $KEPT -and -not (GoesOn $old)) { Drop $old }
    }
    # A mark names its run. As long as that is there, somebody can ask for it.
    $long = (Get-Date).AddHours(-1)
    foreach ($mark in Files $marks) {
        if ($mark.LastWriteTime -lt $long -and -not [System.IO.Directory]::Exists("$runs\$(Line $mark.FullName)")) {
            Drop $mark.FullName
        }
    }
}
function Start-Run($once, $plugin, $root, $config, $own, $bin, $about, [string[]]$argv, $more = @{}) {
    $since = Now
    $began = Began $once
    if ($began) { return $began }
    foreach ($folder in $runs, $going, $marks, $config, $own) { Folder $folder }
    $variables = @{
        APOLLO_PLUGIN_ID = $plugin; APOLLO_PLUGIN_ROOT = $root; APOLLO_PLUGIN_CONFIG_DIR = $config
        APOLLO_PLUGIN_STATE_DIR = $own; APOLLO_ENV = '1'
        APOLLO_BIN_PATH = if ($bin) { $bin } else { Join-Path $base 'apollo.cmd' }
    }
    foreach ($name in $more.Keys) { $variables[$name] = $more[$name] }
    $next = Line (Join-Path $runs '.next')
    $number = if ($next -match '^\d+$') { [long]$next } else { [long](Numbers | Select-Object -First 1) + 1 }
    # Who makes the file has the number. Making the folder would work for several.
    $tries = 0
    while ($true) {
        $run = "$runs\$number"
        try {
            (New-Object System.IO.FileStream "$going\$number", 'CreateNew').Dispose()
            if (-not [System.IO.Directory]::Exists($run)) { break }
            Drop "$going\$number"
        } catch {
            if (-not [System.IO.File]::Exists("$going\$number") -and -not [System.IO.Directory]::Exists($run)) {
                if (++$tries -ge 20) { throw "cannot write to $going" }
                Start-Sleep -Milliseconds 50
            }
        }
        $number++
    }
    Folder $run
    Put "$run\started" "$since`n"
    Put "$run\plugin" "$plugin`n"
    Put "$run\root" "$root`n"
    Put "$run\about" "$about`n"
    # Another start can write it at this moment. That is enough.
    try { Put (Join-Path $runs '.next') "$($number + 1)`n" } catch {}
    # Those that begin at the same moment see each other by their numbers.
    $count = 0
    foreach ($other in Files $going) {
        if ([long]$other.Name -ge $number) { continue }
        if (GoesOn "$runs\$($other.Name)") { $count++ } else { Drop $other.FullName }
    }
    $words = @('carry', $once, $run, $root) + $argv
    $refused = if ($count -ge $MOST) { 'limit' }
        # Windows allows no more in a variable. It would be the same at every try.
        elseif (@($variables.Values) + (ConvertTo-Json -Compress $words) | Where-Object { "$_".Length -ge 32767 }) { 'long' }
    if ($refused) {
        if ($refused -eq 'long') {
            Put "$run\err" "what this command gets is too long for this system, so it did not run`n"
            Put "$run\ended" "$since`n"
        }
        Put "$run\code" "$refused`n"
        Put "$run\mark" "$number`n"
        try { [System.IO.File]::Move("$run\mark", (Join-Path $marks $once)) } catch {}
        Drop "$going\$number"
        return "$(if ($refused -eq 'limit') { 'limit' } else { 'started' }) $number $since"
    }
    $process = try { Apart $words $variables } catch { Drop $run; Drop "$going\$number"; throw }
    # It says with `begun` that it runs the command, or ends.
    while (-not $process.HasExited -and -not [System.IO.File]::Exists("$run\begun")) { Start-Sleep -Milliseconds 20 }
    if ([System.IO.File]::Exists("$run\begun")) { return "started $number $since" }
    # Somebody ended it before the command began, or another one has the mark.
    if ((Line (Join-Path $marks $once)) -eq $number) { Drop (Join-Path $marks $once) }
    Drop $run
    Drop "$going\$number"
    $began = Began $once
    if (-not $began) { throw "cannot write to $marks" }
    $began
}

function Carry($once, $run, $root, [string[]]$argv) {
    $me = Get-Process -Id $PID
    Put "$run\pid" "$PID`n$(Began-At $me)`n"
    # Whoever makes the file is the one that runs it. If this process dies before, somebody else
    # does; if it dies after, the command has begun.
    Put "$run\mark" "$(Split-Path -Leaf $run)`n"
    try { [System.IO.File]::Move("$run\mark", (Join-Path $marks $once)) } catch { return }
    Put "$run\begun" ''
    $ran = Run $root $argv "$run\writing-out" "$run\writing-err"
    Put "$run\ended" "$(Now)`n"
    foreach ($file in 'out', 'err') { [System.IO.File]::Move("$run\writing-$file", "$run\$file") }
    Put "$run\code.new" "$($ran.code)`n"
    [System.IO.File]::Move("$run\code.new", "$run\code")
    $number = Split-Path -Leaf $run
    Drop "$going\$number"
    # Only now and then, as it looks at every run. Nobody waits for it here.
    if ([long]$number % $TIDY -eq 0) { try { Forget } catch {} }
    # What it left behind can still print.
    if ($ran.outputs.Count) { Drain $ran.outputs }
}

function Logs($before, $most, $plugin) {
    foreach ($number in Numbers) {
        if ($most -le 0) { break }
        $run = Join-Path $runs $number
        if ($number -ge [long]$before -or -not [System.IO.File]::Exists("$run\about")) { continue }
        if ($plugin -and (Line "$run\plugin") -cne $plugin) { continue }
        $most = [int]$most - 1
        $goes = GoesOn $run
        $code = Line "$run\code"
        if ($code -eq '-' -and -not $goes) { $code = 'lost' }
        $out, $err = foreach ($name in 'out', 'err') {
            # It gets its name at the end, which can be between two looks.
            , (Bytes @("$run\$name", "$run\writing-$name", "$run\$name"))
        }
        Say "$number $(Line "$run\started") $(Line "$run\ended") $code $($out.Length) $($err.Length)"
        Say (Line "$run\about")
        Raw $out; Raw $err
    }
}

function Places { Say $state; Say $base; Say $here; Say (Script-File); Say (Newest-Or-This) }
# The tables with something in them.
function All-Tables {
    # Core has its own file there while it writes one.
    Files $tables | Where-Object Name -Match '^[a-z0-9-]+$'
}
function Tables {
    Places
    foreach ($table in All-Tables) {
        # Another client can remove it at any moment.
        try { $bytes = [System.IO.File]::ReadAllBytes($table.FullName) } catch { continue }
        Say $table.Name; Say $bytes.Length; Raw $bytes
    }
}
# Forgets the table of a client when nothing is in it, and all that is here when nobody uses it.
function Leave($client) {
    $table = Join-Path $tables $client
    if (-not ([System.IO.FileInfo]$table).Length) { Drop $table }
    # They go only when nothing is in them.
    function Gone($folder) { try { [System.IO.Directory]::Delete($folder) } catch {} }
    Gone $tables
    if (Is-Used) { return }
    foreach ($one in Folders (Join-Path $base 'sessions')) {
        $its = "$($one.FullName)\runs"; $once = "$($one.FullName)\once"
        Drop "$its\.next"
        foreach ($mark in @(Files $once) + @(Files "$($one.FullName)\going")) { if ($mark) { Drop $mark.FullName } }
        Gone $once; Gone "$($one.FullName)\going"; Gone $its; Gone $one.FullName
    }
    Drop "$base\apollo.cmd"
    foreach ($file in Files $base) { if ($file.Name -match '^hooks-\d+\.ps1$') { Drop $file.FullName } }
    # Another client can have come meanwhile. Its script starts again when it is back.
    if (Is-Used) { Settle }
    Gone (Join-Path $base 'sessions'); Gone $base
}
function Is-Used {
    foreach ($one in Folders (Join-Path $base 'sessions')) {
        if ([System.IO.Directory]::Exists("$($one.FullName)\tables") -or @(Folders "$($one.FullName)\runs").Count) { return $true }
    }
    $false
}

function Manifests($paths) {
    Places
    foreach ($path in $paths) {
        $file = if ([System.IO.Directory]::Exists($path)) { Join-Path $path 'apollo-plugin.toml' } else { $path }
        try {
            $bytes = [System.IO.File]::ReadAllBytes($file)
            Say ([System.IO.Path]::GetFullPath($file)); Say $bytes.Length; Raw $bytes
        } catch { Say $path; Say '-' }
    }
}

# Runs core and gives the lines that it prints. Through .NET, as PowerShell takes both texts in the
# code page of the console, which there can be none of.
function Core([string[]]$arguments, [string[]]$lines) {
    $info = New-Object System.Diagnostics.ProcessStartInfo $core, (($arguments | ForEach-Object { Quoted $_ }) -join ' ')
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = $utf8
    $process = [System.Diagnostics.Process]::Start($info)
    $bytes = $utf8.GetBytes((@($lines) + '') -join "`n")
    try { $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length) } catch {}
    try { $process.StandardInput.BaseStream.Flush() } catch {}
    # The line stays open until each answer is there: core ends a program whose caller goes away.
    foreach ($one in $lines) { $process.StandardOutput.ReadLine() }
    $process.StandardInput.Close()
    [void]$process.StandardOutput.ReadToEnd()
    $process.WaitForExit()
}
# Two names in an object can differ only in their case, which ConvertFrom-Json refuses.
function Read-Json($text) {
    if ($PSVersionTable.PSVersion.Major -ge 6) { return ConvertFrom-Json $text -AsHashtable }
    if (-not $script:reader) {
        Add-Type -AssemblyName System.Web.Extensions
        $script:reader = New-Object System.Web.Script.Serialization.JavaScriptSerializer
        $script:reader.MaxJsonLength = [int]::MaxValue
    }
    $script:reader.DeserializeObject($text)
}
function Ask([string[]]$asks) { @(Core 'connect' $asks | Where-Object { $_ } | ForEach-Object { Read-Json $_ }) }
function Question($id, $method, $params) {
    ConvertTo-Json -Compress -Depth 20 ([ordered]@{ jsonrpc = '2.0'; id = $id; method = $method; params = $params })
}
# An object as a table that keeps its order and that this can change.
function As-Table($value) {
    $all = [ordered]@{}
    if ($value) { foreach ($entry in $value.GetEnumerator()) { $all[[string]$entry.Key] = $entry.Value } }
    , $all
}
function Text($value) { if ($value -is [string]) { $value } else { '' } }

# What `Follow` looks after now, what it told last, as JSON, what clients had noted then, the changes that
# wait for their layout, and whether a session begins: `yes`, `no`, or `later` when nobody knows yet.
$event = $null; $last = $null; $notes = @{}; $waits = @{}; $counted = 0; $begins = 'no'

# What a pane, or else a tab or a workspace, is in the layout.
function Place($layout, $space, $tab, $pane) {
    $its = $layout.workspaces | Where-Object { $_.id -eq $space } | Select-Object -First 1
    $at = @{ space = $its; tab = $tab; label = $null; terminal = $null }
    foreach ($one in $layout.workspaces) {
        for ($number = 0; $number -lt @($one.tabs).Count; $number++) {
            $its = @($one.tabs)[$number]
            $has = $pane -and $its.panes -and $its.panes[$pane]
            if ($has -or (-not $pane -and $tab -and $its.id -eq $tab)) {
                $at.tab = $its.id
                $at.label = if ($its.name) { $its.name } else { "$($number + 1)" }
                if ($has) { $at.terminal = $its.panes[$pane].terminal }
            }
        }
    }
    $at
}
# The context of a hook, when no client gave it.
function Context($name, $place, $space, $pane, $cwd, $label) {
    $context = [ordered]@{}
    if ($space) { $context.workspace_id = $space }
    if (-not $label) { $label = $place.space.name }
    if ($label) { $context.workspace_label = $label }
    if ($cwd) { $context.workspace_cwd = $cwd } elseif ($place.space) { $context.workspace_cwd = $place.space.cwd }
    if ($place.tab) { $context.tab_id = $place.tab }
    if ($place.label) { $context.tab_label = $place.label }
    if ($pane) { $context.focused_pane_id = $pane }
    if ($cwd) { $context.focused_pane_cwd = $cwd }
    $context.invocation_source = 'api'; $context.correlation_id = $name
    , $context
}
# Something that this script found out, as it waits until its hooks ran.
function Found($name, $terminal, $data, $agent, $layout) {
    $pane = $terminal.pane
    $space = $pane -replace ':.*'
    $kind = ([regex]'\.').Replace($name, '_', 1)
    $all = [ordered]@{ type = $kind; pane_id = $pane; workspace_id = $space }
    foreach ($entry in $data.GetEnumerator()) { $all[$entry.Key] = $entry.Value }
    $context = Context $name (Place $layout $space $null $pane) $space $pane $terminal.cwd $terminal.space
    if ($agent) { $context.focused_pane_agent = $agent.agent; $context.focused_pane_status = $agent.status }
    @{ terminal = $terminal.id; event = [ordered]@{ event = $kind; data = $all }; context = $context }
}

# The terminals of a list, as this asks for them.
function Terminals($list) {
    $all = @{}
    foreach ($one in $list) {
        if ($one.address -match '/') { continue }
        $labels = $one.labels
        $hidden = $labels['apollo.detached'] -or $labels['tui.popup']
        $all[$one.address] = @{
            id = $one.address; ended = $one.state -eq 'finished'; reason = $one.reason
            pane = if ($hidden) { '' } else { Text $labels['apollo.pane'] }
            seen = Text $labels['apollo.seen']; space = Text $labels['apollo.space-name']
            turn = [long]$one.turn; status = $one.status
            cwd = if ($one.foreground.cwd) { $one.foreground.cwd } else { $one.cwd }
        }
    }
    , $all
}

# The same as `hear` in hooks.sh. False when it has to be done again.
function Hear {
    $ran = @()
    while ($true) {
        $of = $script:event.params
        $which = if ($of.type -eq 'finished') { @{ all = $true } } else { @{} }
        $list, $noted, $client, $layout = Ask @(
            (Question 1 'terminal.list' $which), (Question 2 'doc.get' @{ name = 'apollo.hooks.told' }),
            (Question 3 'doc.get' @{ name = 'apollo.hooks' }), (Question 4 'doc.get' @{ name = 'apollo.layout' }))
        if (-not ($list.result -and $noted.result -and $client.result -and $layout.result)) { return $false }
        $now = [long]$noted.result.now_ms
        $told = $noted.result.value
        # Core forgets the document when it dies. This script still has it, when it lived on.
        $forgot = $null -eq $told
        $script:changed = $forgot -or -not $script:last
        if ($forgot -and $script:last) { $told = Read-Json $script:last }
        $told = As-Table $told
        $first = $null -eq $told.agents
        $agents = As-Table $told.agents; $panes = As-Table $told.panes; $own = As-Table $told.waiting
        $theirs = As-Table $client.result.value.waiting; $shown = As-Table $client.result.value.shown
        # What a client noted before core died goes on among what this script found out itself.
        if ($forgot) {
            foreach ($entry in $script:notes.GetEnumerator()) {
                if (-not $theirs.Contains($entry.Key) -and $entry.Key -notin $told.over) { $own[$entry.Key] = $entry.Value }
            }
        }
        $tell = {
            param($name, $terminal, $data, $agent)
            # Nobody told anything yet: this is how it begins, and no news.
            if ($first -and $name -ne 'pane.exited') { return }
            $id = '{0:D13}-{1:D6}-script' -f $now, (++$script:counted)
            $own[$id] = Found $name $terminal $data $agent $layout.result.value
        }
        # A session begins for a client when that comes for the first time. All start hooks of a session
        # have the same id for their marks, so a plugin that two clients have starts once. As long as
        # nobody knows whether a session begins, `started` is false, and so is `begun` for the clients that
        # wait for it.
        $clients = @(All-Tables | Where-Object Length | ForEach-Object Name)
        $begun = As-Table $told.begun; $began = As-Table $client.result.value.began; $session = $told.session
        $script:begins = 'no'
        if ($forgot -or -not $told.started) {
            $unsure = -not $forgot -and $told.started -eq $false
            $script:begins = Begins $unsure
            if (-not $script:begins) { return $false }
            if (-not $unsure) {
                if ($script:begins -eq 'yes') { $begun = [ordered]@{} }
                foreach ($one in $clients) {
                    if ($script:begins -eq 'no') { $begun[$one] = $true }
                    elseif ($script:begins -eq 'later' -and -not $begun.Contains($one)) { $begun[$one] = $false }
                }
                $session = '{0:D13}-000000-script' -f $now
                $script:changed = $true
            } elseif ($script:begins -ne 'later') {
                # Those that came meanwhile had their beginning.
                foreach ($one in @($begun.Keys)) {
                    if ($script:begins -eq 'no') { $begun[$one] = $true } elseif (-not $begun[$one]) { $begun.Remove($one) }
                }
                $script:changed = $true
            }
        }
        foreach ($one in $clients) {
            if ($begun.Contains($one)) { continue }
            $begun[$one] = $true; $script:changed = $true
            # A client that was here before its hooks came noted that.
            if (-not $began[$one]) { $own['{0:D13}-{1:D6}-script' -f $now, (++$script:counted)] = @{ client = $one } }
        }

        # Core tells everything in its order, but the terminals of now can be further than the event. So
        # an event is only about its own terminal. The snapshot with which the events begin is about all.
        $snapshot = $script:event.terminals -is [array] -or $of.terminals -is [array]
        $all = Terminals $(if ($script:event.terminals -is [array]) { $script:event.terminals }
            elseif ($snapshot) { $of.terminals } else { $list.result.terminals })
        $live = @{}
        foreach ($one in $all.Values) { if (-not $one.ended) { $live[$one.id] = $one } }
        foreach ($id in @($agents.Keys)) { if (-not $live[$id]) { $agents.Remove($id); $script:changed = $true } }
        foreach ($one in @($live.Values | Where-Object { $_.pane })) {
            $its = $of.terminal -eq $one.id
            if (-not $snapshot -and -not ($its -and $of.type -in 'status', 'labels')) { continue }
            $status = if ($its -and $of.type -eq 'status') { $of.data.status } else { $one.status }
            $had = $agents[$one.id]
            # Its turn goes on until its status says something else.
            if ($of.type -eq 'labels' -and $had.status -in 'working', 'blocked') { continue }
            if (-not $status) {
                if (-not $had) { continue }
                & $tell 'pane.agent_detected' $one @{ released = $true }
                $agents.Remove($one.id); $script:changed = $true
                continue
            }
            $agent = if ($status.app) { $status.app } elseif ($one.status.app) { $one.status.app } else { $had.agent }
            if (-not $agent) { continue }
            $word = switch ($status.state) {
                'working' { 'working' } { $_ -in 'blocked', 'error' } { 'blocked' }
                default {
                    if ($one.seen -eq '' -and $had.status -in 'working', 'blocked' -and $one.turn -gt 0) {
                        [void](Core @('label', $one.id, "apollo.seen=$($one.turn - 1)")); 'done'
                    } elseif ($one.seen -ne '' -and $one.turn -gt [long]$one.seen) { 'done' } else { 'idle' }
                }
            }
            if ($had -and $had.agent -eq $agent -and $had.status -eq $word) { continue }
            $new = [ordered]@{ agent = $agent; status = $word }
            if ($had.agent -ne $agent) { & $tell 'pane.agent_detected' $one @{ agent = $agent } $new }
            if ($had.status -ne $word) {
                # A client notes how it shows an agent, such as a title.
                $data = As-Table $shown[$one.id]
                $data.agent_status = $word; $data.agent = $agent
                & $tell 'pane.agent_status_changed' $one $data $new
            }
            $agents[$one.id] = $new; $script:changed = $true
        }

        if ($snapshot) {
            # Those that ended while nobody listened. What ended before anybody did is no news.
            foreach ($id in @($panes.Keys)) {
                $one = $all[$id]
                if ($live[$id]) { continue }
                if ($panes[$id] -and $one.reason -eq 'exited') { $one.pane = $panes[$id]; & $tell 'pane.exited' $one @{} }
                $panes.Remove($id); $script:changed = $true
            }
        } elseif ($of.type -eq 'finished' -and $panes[$of.terminal] -ne '') {
            $one = if ($all[$of.terminal]) { $all[$of.terminal] } else { @{ id = $of.terminal } }
            if ($panes[$one.id]) { $one.pane = $panes[$one.id] }
            # It ended before it was seen with its pane.
            foreach ($tab in $layout.result.value.workspaces.tabs) {
                if ($one.pane -or -not $tab.panes) { continue }
                foreach ($pane in $tab.panes.GetEnumerator()) { if ($pane.Value.terminal -eq $one.id) { $one.pane = $pane.Key } }
            }
            if ($of.data.reason -eq 'exited' -and $one.pane) { & $tell 'pane.exited' $one @{} }
            # Told, also when the answer of core about it is lost.
            $panes[$one.id] = ''; $script:changed = $true
        }
        foreach ($id in @($panes.Keys)) { if ($id -ne $of.terminal -and -not $panes[$id]) { $panes.Remove($id) } }
        # Core can have forgotten a terminal when it tells its end, and then nobody else knows its pane.
        foreach ($one in $live.Values) {
            if ($one.pane) { if ($panes[$one.id] -ne $one.pane) { $panes[$one.id] = $one.pane; $script:changed = $true } }
            elseif ($panes.Contains($one.id)) { $panes.Remove($one.id); $script:changed = $true }
        }

        $over = @(@($told.over) + $ran | Where-Object { $_ -and $theirs.Contains($_) } | Select-Object -Unique)
        if ("$over" -ne "$($told.over)") { $script:changed = $true }
        foreach ($id in $ran) { if ($own.Contains($id)) { $own.Remove($id); $script:changed = $true } }
        $script:notes = $theirs
        if ($script:changed) {
            $value = [ordered]@{ started = $script:begins -ne 'later'; session = $session; begun = $begun; agents = $agents; panes = $panes; waiting = $own; over = $over }
            $script:last = ConvertTo-Json -Compress -Depth 20 $value
            $write = [ordered]@{ name = 'apollo.hooks.told'; ephemeral = $true; version = $noted.result.version; value = $value }
            $said = @(Ask (Question 1 'doc.set' $write))
            if (-not $said.Count -or -not $said[0].result) { return $false }
        }
        $script:event = $null; $ran = @(); $waits = @{}
        $due = @($own.GetEnumerator()) + @($theirs.GetEnumerator() | Where-Object { $_.Key -notin $over })
        foreach ($entry in $due) {
            $id = $entry.Key; $hook = $entry.Value
            # Clocks of computers differ, so what counts is how long this was seen.
            if ($hook.layout) {
                $since = if ($script:waits[$id]) { $script:waits[$id] } else { $now }
                if ($now - $since -lt 10000) { $waits[$id] = $since; continue }
                # Without its change of the layout, nothing happened.
                if ($hook.layout -gt $layout.result.version) { $ran += $id; continue }
            }
            Tell $(if ($hook.event) { $id } else { $session }) $hook $layout.result.value
            $ran += $id
        }
        $script:waits = $waits
        if (-not $ran.Count) { return $true }
    }
}

function Tell($once, $hook, $layout) {
    # What there is none of is not there: this has the variables of its own terminal.
    $more = @{
        APC_TERMINAL_ID = $null; APOLLO_WORKSPACE_ID = $null; APOLLO_TAB_ID = $null; APOLLO_PANE_ID = $null
        APOLLO_PLUGIN_EVENT_JSON = $null
    }
    $event = $hook.event
    if (-not $event) {
        $name = 'startup'
        $context = '{"invocation_source":"startup","correlation_id":"plugin.startup"}'
    } else {
        $name = ([regex]'_').Replace($event.event, '.', 1)
        $context = $hook.context
        if ($context) {
            $space = $context.workspace_id; $tab = $context.tab_id; $pane = $context.focused_pane_id
        } else {
            $ids = @{}
            foreach ($what in 'workspace', 'tab', 'pane') {
                foreach ($at in $event.data, $event.data.workspace, $event.data.tab, $event.data.pane) {
                    if (-not $ids[$what] -and $at) { $ids[$what] = Text $at["${what}_id"] }
                }
            }
            $space = $ids.workspace; $tab = $ids.tab; $pane = $ids.pane
            if (-not $space) { $space = @($event.data.workspace_ids)[0] }
        }
        $place = Place $layout $space $tab $pane
        if (-not $context) { $context = Context $name $place $space $pane }
        $context = ConvertTo-Json -Compress -Depth 20 $context
        $more.APOLLO_PLUGIN_EVENT_JSON = ConvertTo-Json -Compress -Depth 20 $event
        if ($space) { $more.APOLLO_WORKSPACE_ID = $space }
        if ($place.tab) { $more.APOLLO_TAB_ID = $place.tab }
        if ($pane) { $more.APOLLO_PANE_ID = $pane }
        $terminal = if ($hook.terminal) { $hook.terminal } else { $place.terminal }
        if ($terminal) { $more.APC_TERMINAL_ID = $terminal }
    }
    $more.APOLLO_PLUGIN_EVENT = $name; $more.APOLLO_PLUGIN_CONTEXT_JSON = $context
    # A hook would end with this terminal, whose programs Windows ends together. So core runs this file
    # once more, beside it.
    if (-not @(Hooks-For $name $hook.client).Count) { return }
    $argv = @($powershell, '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', $LOAD)
    $text = "$(ConvertTo-Json -Compress @('tell', $once, $name, $more, $hook.client))`n$own_text"
    $run = @{ argv = $argv; input = [Convert]::ToBase64String($utf8.GetBytes($text)); keep_background = $true; timeout = 600 }
    $said = @(Ask (Question 1 'machine.exec' $run))[0]
    if ($null -eq $said.result.code) { throw "core did not run the hooks: $($said.error.message)" }
}

# Every hook, the tables with the newest first. When two clients have a plugin, that of the newest
# table counts.
function Every-Hook {
    $read = @(foreach ($table in All-Tables | Where-Object Length) {
            # One that is not readable does not keep the others from it.
            try {
                ConvertFrom-Json ([System.IO.File]::ReadAllText($table.FullName, $utf8)) |
                    Add-Member client $table.Name -PassThru
            }
            catch { [Console]::Error.WriteLine($_) }
        })
    $seen = @()
    foreach ($table in $read | Sort-Object { [long]$_.written_ms } -Descending) {
        $its = @($table.hooks | Where-Object { $_.id -cnotin $seen })
        $its | ForEach-Object { $_ | Add-Member client $table.client -PassThru -Force }
        $seen += @($its | ForEach-Object id)
    }
}
# Those for an event, all or of one client.
function Hooks-For($name, $client) {
    Every-Hook | Where-Object { $_.event -eq $name -and (-not $client -or $_.client -eq $client) }
}
function Run-Hooks($once, $name, $more, $client) {
    # Those that began have their marks, so only the others are started again.
    for ($try = 0; $try -lt 10; $try++) {
        if ($try) { Start-Sleep -Milliseconds 100 }
        $failed = $null
        # A plugin whose folder is away, as with its disk, hears nothing until it is there again.
        try {
            $all = @(Hooks-For $name $client | Where-Object { [System.IO.Directory]::Exists($_.root) })
        } catch { $failed = $_; continue }
        foreach ($hook in $all) {
            # One that can not start does not keep the others from it.
            try {
                [void](Start-Run "$once-$($hook.name)" $hook.id $hook.root $hook.config $hook.state $hook.bin $hook.about $hook.argv $more)
            } catch { $failed = $_ }
        }
        if (-not $failed) { return }
    }
    [Console]::Error.WriteLine($failed)
}

# Whether a session begins, as `begins` in hooks.sh: no terminal has a program that ran before this core
# did. `later`: nobody knows yet, as core just began and the last programs can still end. $null: core
# does not say. $unsure: that is what this said before.
function Begins($unsure) {
    # The time first: with it after, core would look younger than it is.
    $clock, $status, $list = Ask @((Question 1 'doc.get' @{ name = 'apollo.clock' }),
        (Question 2 'server.status' @{}), (Question 3 'terminal.list' @{}))
    if (-not $clock.result -or -not $status.result -or -not $list.result) { return $null }
    $start = $clock.result.now_ms - $status.result.uptime_ms
    $is_young = $status.result.uptime_ms -lt $ENDING
    # By now a person can have ended the last one.
    if ($unsure -and -not $is_young) { return 'no' }
    $old = @(foreach ($one in $list.result.terminals) {
            if (-not $one.pid -or $one.address -match '/' -or $one.created_ms -ge $start) { continue }
            $all = @(Ask (Question 1 'terminal.processes' @{ terminal = $one.address }))[0].result.processes
            if ($all | Where-Object { $_.pid -eq $one.pid -and $_.started_ms -lt $start }) { $one.address }
        })
    if (-not $old.Count) { return 'yes' }
    # When this script lived on, nothing was stopped.
    if ($is_young -and $env:APC_TERMINAL_ID -notin $old) { 'later' } else { 'no' }
}

# Runs the hooks until somebody ends its terminal: the client that takes the last hook away, or a
# person.
function Follow {
    while ($true) {
        $info = New-Object System.Diagnostics.ProcessStartInfo $core, 'events'
        $info.UseShellExecute = $false
        $info.RedirectStandardOutput = $true
        $info.StandardOutputEncoding = $utf8
        $events = [System.Diagnostics.Process]::Start($info)
        while ($null -ne ($line = $events.StandardOutput.ReadLine())) {
            $script:event = try { Read-Json $line } catch { $null }
            $of = $script:event.params
            if ($script:event.method -eq 'heartbeat') {
                # Every 15 seconds. Nobody tells when a client died in the middle.
                if (-not $script:waits.Count) { continue }
                $script:event = $null
            } elseif ($of.type -eq 'lost') {
                # It can be the last one from before core began. A terminal that is kept does not finish then.
                if ($script:begins -ne 'later') { continue }
            } elseif (-not ($script:event.terminals -is [array] -or $of.terminals -is [array] -or
                    $of.type -in 'status', 'finished', 'labels', 'created')) {
                # The documents of other computers are in this stream too.
                if ($of.type -ne 'doc' -or $of.data.name -ne 'apollo.hooks' -or $of.machine) { continue }
            }
            for ($try = 0; $try -lt 20; $try++) {
                if ($try) { Start-Sleep 1 }
                $done = try { Hear } catch { [Console]::Error.WriteLine("$_ $($_.ScriptStackTrace)"); $false }
                if ($done) { break }
            }
            # Core starts this again, with a new snapshot.
            if (-not $done) { exit 1 }
        }
        Start-Sleep 1
    }
}

Settle
switch ($job) {
    'start' {
        try { Say (Start-Run $rest[0] $rest[1] $rest[2] $rest[3] $rest[4] $rest[5] $rest[6] @($rest | Select-Object -Skip 7)) }
        catch { Fail $_ }
    }
    'carry' { Carry $rest[0] $rest[1] $rest[2] @($rest | Select-Object -Skip 3) }
    'logs' { Logs $rest[0] $rest[1] $rest[2] }
    'manifests' { Manifests $rest }
    'tables' { Tables }
    'leave' { Leave $rest[0] }
    'tell' {
        $more = @{}
        foreach ($one in $rest[2].PSObject.Properties) { $more[$one.Name] = $one.Value }
        Run-Hooks $rest[0] $rest[1] $more $rest[3]
    }
    'follow' {
        $own_text = if ($script) { $script } else { [System.IO.File]::ReadAllText($PSCommandPath, $utf8) }
        Follow
    }
    default { Fail "no job $job" }
}
