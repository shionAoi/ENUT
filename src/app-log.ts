import type { Agent } from './types.ts';

export type LogLevel = 'info' | 'warn' | 'error';
export interface LogEntry { at: number; level: LogLevel; message: string }

// shortcut: in-memory only, lost on restart; persist to a file if users need logs across crashes.
const MAX_ENTRIES = 500;
const MAX_MESSAGE = 2000;
export const appLog: LogEntry[] = [];
const listeners = new Set<() => void>();
const agentStates = new Map<string, string>();

export function log(level: LogLevel, message: string): void {
  appLog.push({ at: Date.now(), level, message: message.slice(0, MAX_MESSAGE) });
  if (appLog.length > MAX_ENTRIES) appLog.splice(0, appLog.length - MAX_ENTRIES);
  listeners.forEach(listener => listener());
}

export function clearLog(): void {
  appLog.length = 0;
  agentStates.clear();
  listeners.forEach(listener => listener());
}

export function onLog(listener: () => void): void { listeners.add(listener); }

export function formatLog(entries: LogEntry[] = appLog): string {
  return entries.map(entry => `${new Date(entry.at).toISOString()} ${entry.level.toUpperCase()} ${entry.message}`).join('\n');
}

const text = (reason: unknown) => reason instanceof Error ? reason.message : String(reason);

/** Wraps an IPC call; arguments are never logged because they can carry credentials or auth codes. */
export function logged<T>(call: (command: string, args?: Record<string, unknown>) => Promise<T>) {
  return async (command: string, args?: Record<string, unknown>): Promise<T> => {
    try {
      return await call(command, args);
    } catch (reason) {
      log('error', `${command} failed: ${text(reason)}`);
      throw reason;
    }
  };
}

export function trackAgents(agents: Agent[]): void {
  for (const agent of agents) {
    const state = `${agent.status}, ${agent.connected ? 'connected' : 'disconnected'} — ${agent.message}`;
    if (agentStates.get(agent.id) === state) continue;
    agentStates.set(agent.id, state);
    log(agent.status === 'error' ? 'error' : 'info', `${agent.name}: ${state}`);
  }
}

export function captureGlobalErrors(target: Window): void {
  target.addEventListener('error', event => log('error', `Uncaught: ${event.message}`));
  target.addEventListener('unhandledrejection', event => log('error', `Unhandled rejection: ${text(event.reason)}`));
}
