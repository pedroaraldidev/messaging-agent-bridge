// Mantém o processo do bridge rodando enquanto o plugin estiver ativo: reinicia com espera
// crescente quando ele cai. Sem I/O próprio: o processo e o relógio chegam por parâmetro.

/** Processo filho, do ponto de vista do supervisor. */
export type Child = {
  kill(): void;
  onExit(listener: (code: number | null) => void): void;
};

export type Spawn = (command: string, args: string[], env: Record<string, string>) => Child;

export type Clock = {
  now(): number;
  setTimer(fn: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
};

const MIN_DELAY_MS = 1_000;
const MAX_DELAY_MS = 60_000;
/** Depois de tanto tempo rodando, a próxima queda recomeça a contagem da espera. */
const RESET_AFTER_MS = 5 * 60_000;

/** Espera antes da tentativa `attempt` (0 = primeira): 1 s, 2 s, 4 s... até 60 s. */
export function backoffDelay(attempt: number): number {
  return Math.min(MAX_DELAY_MS, MIN_DELAY_MS * 2 ** attempt);
}

export const systemClock: Clock = {
  now: () => Date.now(),
  setTimer: (fn, ms) => setTimeout(fn, ms),
  clearTimer: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

type Launch = { command: string; args: string[]; env: Record<string, string> };

export class Supervisor {
  private child: Child | null = null;
  private timer: unknown = null;
  private launch: Launch | null = null;
  private attempt = 0;
  private startedAt = 0;
  private readonly spawn: Spawn;
  private readonly log: (line: string) => void;
  private readonly clock: Clock;

  constructor(spawn: Spawn, log: (line: string) => void, clock: Clock = systemClock) {
    this.spawn = spawn;
    this.log = log;
    this.clock = clock;
  }

  /** Começa a rodar (ou troca o programa e o ambiente, reiniciando). */
  start(command: string, args: string[], env: Record<string, string>): void {
    this.stop();
    this.launch = { command, args, env };
    this.attempt = 0;
    this.run();
  }

  /** Para o processo e cancela qualquer reinício pendente. */
  stop(): void {
    this.launch = null;
    if (this.timer !== null) {
      this.clock.clearTimer(this.timer);
      this.timer = null;
    }
    const child = this.child;
    this.child = null;
    child?.kill();
  }

  running(): boolean {
    return this.child !== null;
  }

  private run(): void {
    if (this.launch === null) return;
    const { command, args, env } = this.launch;
    this.startedAt = this.clock.now();
    const child = this.spawn(command, args, env);
    this.child = child;
    child.onExit((code) => {
      // Ignora a saída de um processo que já foi substituído ou parado.
      // stop() zera o filho antes de matá-lo, então isto também cobre a saída depois de parar.
      if (this.child !== child) return;
      this.child = null;

      if (this.clock.now() - this.startedAt >= RESET_AFTER_MS) this.attempt = 0;
      const delay = backoffDelay(this.attempt);
      this.attempt += 1;
      this.log(`o bridge parou (código ${code ?? 'desconhecido'}); tenta de novo em ${delay / 1000} s`);
      this.timer = this.clock.setTimer(() => {
        this.timer = null;
        this.run();
      }, delay);
    });
  }
}
