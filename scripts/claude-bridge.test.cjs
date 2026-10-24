const { test } = require('node:test');
const assert = require('node:assert/strict');
const { mkdtempSync, copyFileSync, readFileSync, writeFileSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { spawnSync } = require('node:child_process');

test('Claude bridge copies only documented quota fields and preserves status line output', {skip: process.platform !== 'win32'}, () => {
  const dir = mkdtempSync(join(tmpdir(), 'earlybolt-statusline-'));
  try {
    const script = join(dir, 'statusline.ps1');
    copyFileSync(join(__dirname, '../src-tauri/src/claude_statusline.ps1'), script);
    const previousScript = join(dir, '기존상태줄.ps1');
    writeFileSync(previousScript, '[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)\n[IO.File]::WriteAllText((Join-Path $PSScriptRoot "previous-input.json"), [Console]::In.ReadToEnd(), [Text.UTF8Encoding]::new($false))\nWrite-Output "previous-status-line"\n');
    writeFileSync(join(dir, 'previous-statusline.json'), JSON.stringify({type: 'command', command: `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "${previousScript}"`}));
    const payload = {session_id: 'DO-NOT-COPY', workspace: {current_dir: 'C:\\작업\\프로젝트'}, rate_limits: {
      five_hour: {used_percentage: 23.5, resets_at: 1893456000}, seven_day: {used_percentage: 61, resets_at: 1893542400}
    }};
    const run = spawnSync('powershell.exe', ['-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'RemoteSigned', '-File', script], {input: JSON.stringify(payload), encoding: 'utf8'});
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /previous-status-line/);
    assert.deepEqual(JSON.parse(readFileSync(join(dir, 'previous-input.json'), 'utf8')), payload);
    const text = readFileSync(join(dir, 'usage.json'), 'utf8');
    const snapshot = JSON.parse(text);
    assert.equal(snapshot.five_hour.utilization, 23.5);
    assert.equal(snapshot.seven_day.utilization, 61);
    assert.ok(snapshot.checked_at > 0);
    assert.doesNotMatch(text, /DO-NOT-COPY|session_id/);
    let health = JSON.parse(readFileSync(join(dir, 'connection.json'), 'utf8'));
    assert.ok(health.received_at > 0);
    assert.equal(health.missing_limits, false);
    const pending = spawnSync('powershell.exe', ['-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'RemoteSigned', '-File', script], {input: JSON.stringify({session_id: 'DO-NOT-COPY'}), encoding: 'utf8'});
    assert.equal(pending.status, 0, pending.stderr);
    assert.deepEqual(JSON.parse(readFileSync(join(dir, 'usage.json'), 'utf8')), snapshot);
    health = JSON.parse(readFileSync(join(dir, 'connection.json'), 'utf8'));
    assert.equal(health.missing_limits, true);
  } finally {
    assert.ok(dir.startsWith(join(tmpdir(), 'earlybolt-statusline-')));
    rmSync(dir, {recursive: true, force: true});
  }
});
