import assert from 'node:assert/strict'
import { test } from 'node:test'
import { backoffDelay, Supervisor, type Clock, type Spawn } from './supervisor.ts'

/** Relógio controlado pelo teste: os temporizadores só disparam quando o teste manda. */
function fakeClock() {
  let now = 0
  const timers: { fn: () => void; at: number; cancelled: boolean }[] = []
  const clock: Clock = {
    now: () => now,
    setTimer(fn, ms) {
      const timer = { fn, at: now + ms, cancelled: false }
      timers.push(timer)
      return timer
    },
    clearTimer(handle) {
      ;(handle as { cancelled: boolean }).cancelled = true
    },
  }
  return {
    clock,
    advance(ms: number) {
      now += ms
    },
    /** Dispara o próximo temporizador pendente, avançando o relógio até ele. */
    fireNext(): boolean {
      const next = timers
        .filter((t) => !t.cancelled)
        .sort((a, b) => a.at - b.at)[0]
      if (!next) return false
      next.cancelled = true
      now = Math.max(now, next.at)
      next.fn()
      return true
    },
  }
}

type FakeProcess = {
  command: string;
  env: Record<string, string>;
  killed: boolean;
  exit(code: number | null): void;
};

/** Processos falsos: cada um guarda o que foi pedido e deixa o teste derrubá-lo. */
function fakeSpawn() {
  const children: FakeProcess[] = [];
  const spawn: Spawn = (command, _args, env) => {
    let listener: ((code: number | null) => void) | null = null;
    const proc: FakeProcess = {
      command,
      env,
      killed: false,
      exit(code) {
        listener?.(code);
      },
    };
    children.push(proc);
    return {
      kill() {
        proc.killed = true;
      },
      onExit(fn) {
        listener = fn;
      },
    };
  };
  return { spawn, children };
}

test('backoff doubles from one second and stops at a minute', () => {
  assert.equal(backoffDelay(0), 1_000);
  assert.equal(backoffDelay(1), 2_000);
  assert.equal(backoffDelay(2), 4_000);
  assert.equal(backoffDelay(20), 60_000);
});

test('starts the program with its arguments and environment', () => {
  const { spawn, children } = fakeSpawn();
  const { clock } = fakeClock();
  const supervisor = new Supervisor(spawn, () => {}, clock);

  supervisor.start('messaging-agent-bridge', [], { MODE: 'http' });

  assert.equal(children.length, 1);
  assert.equal(children[0]?.command, 'messaging-agent-bridge');
  assert.equal(children[0]?.env.MODE, 'http');
  assert.equal(supervisor.running(), true);
});

test('restarts after a crash, waiting longer each time', () => {
  const { spawn, children } = fakeSpawn();
  const timers = fakeClock();
  const logs: string[] = [];
  const supervisor = new Supervisor(spawn, (line) => logs.push(line), timers.clock);

  supervisor.start('bridge', [], {});
  children[0]?.exit(1);
  assert.equal(supervisor.running(), false);
  assert.equal(children.length, 1);

  assert.equal(timers.fireNext(), true);
  assert.equal(children.length, 2);
  assert.ok(logs[0]?.includes('1 s'));
  children[1]?.exit(1);

  assert.equal(timers.fireNext(), true);
  assert.equal(children.length, 3);
  assert.ok(logs[1]?.includes('2 s'));
});

test('stop kills the program and cancels a pending restart', () => {
  const { spawn, children } = fakeSpawn();
  const timers = fakeClock();
  const supervisor = new Supervisor(spawn, () => {}, timers.clock);

  supervisor.start('bridge', [], {});
  children[0]?.exit(1);
  supervisor.stop();

  assert.equal(timers.fireNext(), false);
  assert.equal(children.length, 1);
  assert.equal(supervisor.running(), false);
});

test('a long run resets the wait before the next restart', () => {
  const { spawn, children } = fakeSpawn();
  const timers = fakeClock();
  const logs: string[] = [];
  const supervisor = new Supervisor(spawn, (line) => logs.push(line), timers.clock);

  // Três quedas seguidas: esperas de 1 s, 2 s e 4 s.
  supervisor.start('bridge', [], {});
  children[0]?.exit(1);
  timers.fireNext();
  children[1]?.exit(1);
  timers.fireNext();
  children[2]?.exit(1);
  assert.ok(logs[2]?.includes('4 s'));

  // Depois de uma execução longa, a próxima queda volta a esperar 1 s.
  timers.fireNext();
  timers.advance(10 * 60_000);
  children[3]?.exit(1);
  assert.ok(logs[3]?.includes('1 s'));
});

test('starting again replaces the running program', () => {
  const { spawn, children } = fakeSpawn();
  const { clock } = fakeClock();
  const supervisor = new Supervisor(spawn, () => {}, clock);

  supervisor.start('bridge', [], { MODE: 'http', API_TOKEN: 'antigo' });
  supervisor.start('bridge', [], { MODE: 'http', API_TOKEN: 'novo' });

  assert.equal(children.length, 2);
  assert.equal(children[0]?.killed, true);
  assert.equal(children[1]?.env.API_TOKEN, 'novo');
});

test('the old program exiting after a replacement or a stop is ignored', () => {
  const { spawn, children } = fakeSpawn();
  const timers = fakeClock();
  const logs: string[] = [];
  const supervisor = new Supervisor(spawn, (line) => logs.push(line), timers.clock);

  supervisor.start('bridge', [], {});
  supervisor.start('bridge', [], {});
  children[0]?.exit(1);
  assert.equal(logs.length, 0);

  supervisor.stop();
  children[1]?.exit(0);
  assert.equal(logs.length, 0);
  assert.equal(timers.fireNext(), false);
});

test('an exit without a code is logged as unknown', () => {
  const { spawn, children } = fakeSpawn();
  const logs: string[] = [];
  const supervisor = new Supervisor(spawn, (line) => logs.push(line), fakeClock().clock);
  supervisor.start('bridge', [], {});
  children[0]?.exit(null);
  assert.ok(logs[0]?.includes('código desconhecido'));
});

test('a restart timer that fires after stop does nothing', () => {
  const { spawn, children } = fakeSpawn();
  // Relógio que não cancela: simula o temporizador disparando mesmo assim.
  let pending: (() => void) | null = null;
  const clock: Clock = {
    now: () => 0,
    setTimer: (fn) => {
      pending = fn;
      return 1;
    },
    clearTimer: () => {},
  };
  const supervisor = new Supervisor(spawn, () => {}, clock);
  supervisor.start('bridge', [], {});
  children[0]?.exit(1);
  supervisor.stop();
  (pending as unknown as () => void)();
  assert.equal(children.length, 1);
});

test('the system clock schedules and cancels real timers', async () => {
  const { systemClock } = await import('./supervisor.ts');
  assert.equal(typeof systemClock.now(), 'number');
  let fired = false;
  const handle = systemClock.setTimer(() => {
    fired = true;
  }, 1);
  const cancelled = systemClock.setTimer(() => {
    throw new Error('não deveria disparar');
  }, 5);
  systemClock.clearTimer(cancelled);
  await new Promise((resolve) => setTimeout(resolve, 30));
  systemClock.clearTimer(handle);
  assert.equal(fired, true);
});
