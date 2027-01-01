# installed by apollo
# managed by apollo; installing or updating it again overwrites this file.
# add your own hooks beside this file instead of editing it.
# APOLLO_INTEGRATION_ID=@ID@
# APOLLO_INTEGRATION_VERSION=@VERSION@

# Tells apollo-core what this agent does and which conversation it has open, and tells some agents
# that they run in Apollo and what they are called there. It needs only core, never fails, and never
# makes the agent wait for long.

param([string]$Action = "session")

$Agent = "@AGENT@"
$FolderVariable = "@FOLDER@"
$Terminal = $env:APC_TERMINAL_ID

function Exit-Hook {
    # Antigravity and Cursor want an object, whatever happened.
    if ($Agent -in "agy", "cursor") { [Console]::Out.WriteLine("{}") }
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Terminal)) { Exit-Hook }
# Anything else in it is below the current folder, and a project can have a program of any name.
$env:PATH = ($env:PATH -split ";" | Where-Object { $_ -match '^"?([A-Za-z]:[\\/]|\\\\)' }) -join ";"
# Another program can have the short name of core, so that comes last.
$Apc = foreach ($name in "apollo-core", "$env:LOCALAPPDATA\Programs\apollo-core\apollo-core.exe", "apc") {
    $found = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found) { $found.Source; break }
}
if (-not $Apc) { Exit-Hook }

# Runs core without a window, gives it these lines, and answers what it printed. After three seconds
# it is stopped, so the agent never waits longer.
function Invoke-Apc {
    param([string[]]$Arguments, [string[]]$Lines = @())
    try {
        $quoted = foreach ($argument in $Arguments) {
            '"' + ($argument -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
        }
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = $Apc
        $info.Arguments = $quoted -join " "
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $info.StandardOutputEncoding = [System.Text.Encoding]::UTF8
        $process = [System.Diagnostics.Process]::Start($info)
        $output = $process.StandardOutput.ReadToEndAsync()
        $null = $process.StandardError.ReadToEndAsync()
        $bytes = [System.Text.Encoding]::UTF8.GetBytes((@($Lines) + "") -join "`n")
        $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(3000)) { $process.Kill(); return @() }
        return $output.Result -split "`n" | Where-Object { $_ }
    } catch {
        return @()
    }
}

function New-Call {
    param([int]$Id, [string]$Method, [System.Collections.IDictionary]$Params = @{})
    $all = [ordered]@{ terminal = $Terminal }
    foreach ($name in $Params.Keys) { $all[$name] = $Params[$name] }
    [ordered]@{ jsonrpc = "2.0"; id = $Id; method = "terminal.$Method"; params = $all } | ConvertTo-Json -Compress -Depth 8
}

function Test-Shell {
    param($Process)
    $name = "$(@($Process.argv)[0])" -replace '^.*[\\/]', '' -replace '^-', '' -replace '\.exe$', ''
    $name -in "cmd", "powershell", "pwsh", "sh", "bash", "dash", "zsh", "fish"
}

# Whether this conversation has no message of the person yet. Claude Code can't open such a one.
function Test-New {
    if ($Agent -cne "claude" -or $event -cne "SessionStart" -or (Get-Field source) -cnotin "startup", "clear") { return $false }
    $transcript = Get-Field transcript_path
    if (-not $transcript -or -not (Test-Path -LiteralPath $transcript)) { return $true }
    try { return -not (Select-String -LiteralPath $transcript -Pattern '"type": ?"user"' -CaseSensitive -Quiet -ErrorAction Stop) }
    catch { return $false }
}

# Claude Code, Codex and Copilot read what the hook prints at the start of a conversation. Claude Code
# also takes its title from there, and with each message: a new name comes with the next one. Only a
# name that a person gave, as core makes the others of that title.
function Write-Introduction {
    param($Names)
    if ($Agent -cnotin "claude", "codex", "copilot" -or (Test-Path Env:GROK_SESSION_ID)) { return }
    if ($event -cin "PostToolUse", "Stop") { return }
    $title = if ($Names -and $Names.given) { "$($Names.agent)" } else { "" }
    if ($event -ceq "UserPromptSubmit" -and (-not $title -or $title -ceq (Get-Field session_title))) { return }
    $called = if ($title) { " Your name there is `"$title`"." } else { "" }
    $about = "You run in Apollo. Your id there is $Terminal.$called" + ' Everything goes with `apc` first: other agents, messages to them, helpers, background commands, servers and all that keeps running. `apc ls` lists, `apc send` talks, `apc run` starts, `apc wait` waits. Use tools of your own for this only when the person or their instructions ask for them. The id is for agents: use it in commands and to keep track of an agent, as it never changes. The name is for people: call an agent by its name when you speak with a person. Read `apc --skill` before you use it for the first time.'
    $said = if ($Agent -ceq "copilot") { @{ additionalContext = $about } } else {
        $inner = [ordered]@{ hookEventName = $(if ($event) { $event } else { "SessionStart" }); additionalContext = $about }
        if ($Agent -ceq "claude" -and $title) { $inner.sessionTitle = $title }
        @{ hookSpecificOutput = $inner }
    }
    # As bytes: the console can have another code page than UTF-8.
    $bytes = [System.Text.Encoding]::UTF8.GetBytes(($said | ConvertTo-Json -Compress -Depth 4) + "`n")
    $out = [Console]::OpenStandardOutput()
    $out.Write($bytes, 0, $bytes.Length)
    $out.Flush()
}

# Writes the conversation on the terminal, and gives core the command that opens it again: one that
# only begins again with the same options, as long as there is nothing to open.
function Set-Conversation {
    param([string]$Id)
    if ($Id -cnotmatch '^[A-Za-z0-9._:][A-Za-z0-9._:-]{0,199}$') { return }
    $answers = @(Invoke-Apc @("connect") @((New-Call 1 "processes"), (New-Call 2 "get")) | ForEach-Object { $_ | ConvertFrom-Json })
    $processes = @{}
    foreach ($process in ($answers | Where-Object id -eq 1).result.processes) { $processes[[int]$process.pid] = $process }
    $labels = ($answers | Where-Object id -eq 2).result.labels

    # This process and those that started it, the nearest first.
    $above = @()
    for ($next = $PID; $processes.ContainsKey([int]$next) -and $above.Count -lt 64; $next = $processes[[int]$next].parent) { $above += $processes[[int]$next] }
    # The agent is the nearest one that is no shell.
    $at = 0
    while ($at -lt $above.Count -and (Test-Shell $above[$at])) { $at++ }
    if ($at -ge $above.Count) { Write-Introduction; return }
    # Inside of another agent that has a conversation here, this one says nothing.
    foreach ($process in $above | Select-Object -Skip ($at + 1)) {
        if ("$($process.pid)" -eq $labels.'apollo.conversation-pid') { return }
    }
    Write-Introduction ($answers | Where-Object id -eq 2).result.names
    # Each message of the person comes here, and only the first one is news. The end of an answer only
    # helps when core missed that one.
    if ($Agent -ceq "claude" -and $event -cne "SessionStart") {
        $itself = "$($above[$at].pid)"
        $mine = $labels.'apollo.conversation' -ceq "$Agent/$Id" -and $labels.'apollo.conversation-pid' -eq $itself
        $isNew = $labels.'apollo.conversation-new' -eq $itself
        if (($mine -and -not $isNew) -or ($event -cne "UserPromptSubmit" -and -not $mine)) { return }
    }
    $new = Test-New
    $folder = if ($FolderVariable) { "$([Environment]::GetEnvironmentVariable($FolderVariable))" } else { "" }
    $calls = @(New-Call 1 "label" @{ labels = [ordered]@{
        "apollo.conversation" = "$Agent/$Id"
        "apollo.conversation-pid" = "$($above[$at].pid)"
        "apollo.conversation-folder" = $folder
        "apollo.conversation-new" = if ($new) { "$($above[$at].pid)" } else { "" }
    } })
    # What is there for the one before this must not start this one.
    # Another process there can have a command of its own by now. Then this is refused.
    $again = if ($labels.'apollo.resume') { New-Call 2 "resume" @{ argv = $null; pid = $above[$at].pid } }
    # Nothing in the pipe is an error that `catch` does not get, and it would be printed.
    try { $resume = if ($labels.'apollo.resume') { $labels.'apollo.resume' | ConvertFrom-Json } } catch { $resume = $null }
    if ($resume -and $resume.agent -ceq $Agent -and @($resume.argv).Count) {
        for ($i = $at; $i -lt $above.Count -and ($i -eq $at -or (Test-Shell $above[$i])); $i++) {
            if ($above[$i].pid -eq $resume.pid -and $above[$i].started_ms -eq $resume.started_ms) {
                # Only the first place: a later one is what the person wrote.
                $done = $false
                $words = @($resume.argv)
                if ($new -and $words.Count -gt 2 -and $words[-2] -ceq "--resume" -and $words[-1] -ceq "{conversation}") {
                    $words = @($words[0..($words.Count - 3)])
                }
                $argv = @(foreach ($word in $words) {
                    $place = "$word".IndexOf("{conversation}")
                    if ($done -or $place -lt 0) { $word; continue }
                    $done = $true
                    # Letta has one conversation without an id for each of its agents.
                    if ($Agent -eq "letta" -and $Id.StartsWith("default:")) { "default"; "--agent"; $Id.Substring(8) }
                    else { $word.Remove($place, 14).Insert($place, $Id) }
                })
                $again = New-Call 2 "resume" @{ argv = $argv; pid = $resume.pid; key = "$Agent/$Id" }
                break
            }
        }
    }
    if ($again) { $calls += $again }
    $null = Invoke-Apc @("connect") $calls
}

if ($Action -in "working", "blocked", "idle") {
    # These are the only ones whose hooks tell their state.
    if ($Agent -in "kimi", "mastracode") { $null = Invoke-Apc @("report", $Action, "--app", $Agent, "--source", "apollo.$Agent") }
    Exit-Hook
}
if ($Action -ne "session") { Exit-Hook }

# Read as bytes, so that text is right also when the console has another code page than UTF-8.
$reader = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8)
try { $payload = $reader.ReadToEnd() | ConvertFrom-Json } catch { Exit-Hook }

# The first of these fields that is a text.
function Get-Field {
    foreach ($name in $args) {
        $property = $payload.PSObject.Properties | Where-Object { $_.Name -ceq $name }
        if ($property -and $property.Value -is [string] -and $property.Value) { return $property.Value }
    }
    return ""
}

$event = Get-Field hook_event_name hookEventName
$id = Get-Field session_id sessionId
switch ($Agent) {
    "claude" {
        # Cursor runs the hooks of Claude Code too, and has its own.
        if ($event -cnotin "SessionStart", "UserPromptSubmit", "PostToolUse", "Stop" -or (Test-Path Env:CURSOR_VERSION) -or (Get-Field cursor_version agent_id)) { Exit-Hook }
        # Grok runs those for messages too, and has its own.
        if ($event -cne "SessionStart" -and (Test-Path Env:GROK_SESSION_ID)) { Exit-Hook }
    }
    "codex" {
        if ($event -and $event -cne "SessionStart") { Exit-Hook }
        if (-not (Get-Field transcript_path)) { Exit-Hook }
        if ($env:CODEX_THREAD_ID -and $env:CODEX_THREAD_ID -cne $id) { Exit-Hook }
    }
    "copilot" {
        if ($event) {
            if (($event -replace '[_-]', '') -ne "sessionstart") { Exit-Hook }
        } elseif (Get-Field prompt tool_name toolName notification_type notificationType stop_reason stopReason reason) { Exit-Hook }
    }
    "cursor" {
        if ($event -and $event -cne "sessionStart") { Exit-Hook }
        if (-not $id) { $id = Get-Field conversation_id conversationId }
    }
    "devin" {
        if (-not $id) {
            if ($event -eq "UserPromptSubmit" -or ($event -eq "SessionStart" -and (Get-Field source) -eq "startup")) { Exit-Hook }
            try {
                $here = if ($env:DEVIN_PROJECT_DIR) { $env:DEVIN_PROJECT_DIR } else { (Get-Location).Path }
                $id = "$((devin list --format json | ConvertFrom-Json | Where-Object working_directory -eq $here | Select-Object -First 1).id)"
            } catch { Exit-Hook }
        }
    }
    "grok" {
        if ($event -and ($event -replace '_', '') -ne "sessionstart") { Exit-Hook }
        if ($env:GROK_SESSION_ID) { $id = $env:GROK_SESSION_ID }
    }
    "agy" { $id = Get-Field conversationId }
    "letta" {
        $id = Get-Field conversation_id
        if ($id -ceq "default") {
            $owner = Get-Field agent_id
            $id = if ($owner) { "default:$owner" } else { "" }
        }
    }
}
if ($id) { Set-Conversation $id }
Exit-Hook
