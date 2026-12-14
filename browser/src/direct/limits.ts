// The budgets the daemon keeps (src/limits.rs), kept here when there is no
// daemon: tool calls a minute, actions a minute, and characters reads may
// return per chat in a rolling hour. Zero is no limit, the default, as on
// Desktop; an administrator sets them through the browser's managed policy
// (static/managed-schema.json). Counted in the service worker's memory, so a
// restart of the worker starts them again, like a daemon restart.

import { ToolError } from "../errors.js";

export interface Limits {
  calls_per_minute: number;
  changes_per_minute: number;
  read_chars_per_chat_hour: number;
}

export const NO_LIMITS: Limits = { calls_per_minute: 0, changes_per_minute: 0, read_chars_per_chat_hour: 0 };
export const READ_CHARS_PER_CALL = 32_000;

const MINUTE = 60_000;
const HOUR = 3_600_000;

export class Limiter {
  private calls: number[] = [];
  private changes: number[] = [];
  private reads = new Map<string, { at: number; chars: number }[]>();

  constructor(public limits: Limits = NO_LIMITS, private readonly now: () => number = Date.now) {}

  checkCall(): void {
    this.calls = this.window(this.calls, MINUTE);
    if (this.limits.calls_per_minute > 0 && this.calls.length >= this.limits.calls_per_minute) {
      throw new ToolError("rate_limited", `This browser takes ${this.limits.calls_per_minute} tool calls a minute, and they are used up. Try again in a minute.`);
    }
    this.calls.push(this.now());
  }

  checkChange(): void {
    this.changes = this.window(this.changes, MINUTE);
    if (this.limits.changes_per_minute > 0 && this.changes.length >= this.limits.changes_per_minute) {
      throw new ToolError("rate_limited", `This browser takes ${this.limits.changes_per_minute} actions a minute, and they are used up. Try again in a minute.`);
    }
    this.changes.push(this.now());
  }

  // Characters one read may return now for `chat`.
  readAllowance(chat: string): number {
    const budget = this.limits.read_chars_per_chat_hour;
    if (budget <= 0) return READ_CHARS_PER_CALL;
    const used = this.readsOf(chat).reduce((sum, read) => sum + read.chars, 0);
    const left = budget - used;
    if (left <= 0) {
      throw new ToolError("rate_limited", "This chat read as much from this browser as its hourly budget allows. Try again later.");
    }
    return Math.min(READ_CHARS_PER_CALL, left);
  }

  recordRead(chat: string, chars: number): void {
    if (this.limits.read_chars_per_chat_hour <= 0 || chars <= 0) return;
    const reads = this.readsOf(chat);
    reads.push({ at: this.now(), chars });
    this.reads.set(chat, reads);
  }

  // The characters one read may return now for `chat`, held for it until
  // it ends: two reads in the same chat at once can't both be given what's
  // left of the hour. `settle` keeps what the read returned and gives back
  // the rest; call it with 0 when the read failed. What it kept counts from
  // when the read ended, as a read recorded then did: a slow read returned
  // its characters then, so its hour starts then.
  reserveRead(chat: string): { allowance: number; settle(chars: number): void } {
    const allowance = this.readAllowance(chat);
    if (this.limits.read_chars_per_chat_hour <= 0) return { allowance, settle: () => {} };
    const held = { at: this.now(), chars: allowance };
    const reads = this.readsOf(chat);
    reads.push(held);
    this.reads.set(chat, reads);
    let settled = false;
    return {
      allowance,
      settle: (chars: number) => {
        if (settled) return;
        settled = true;
        held.chars = Math.max(0, chars);
        held.at = this.now();
      },
    };
  }

  private readsOf(chat: string): { at: number; chars: number }[] {
    const since = this.now() - HOUR;
    const reads = (this.reads.get(chat) ?? []).filter((read) => read.at > since);
    this.reads.set(chat, reads);
    return reads;
  }

  private window(times: number[], span: number): number[] {
    const since = this.now() - span;
    return times.filter((time) => time > since);
  }
}

export function limitsFrom(managed: unknown): Limits {
  const value = (managed && typeof managed === "object" ? managed : {}) as Record<string, unknown>;
  const count = (entry: unknown) => typeof entry === "number" && Number.isInteger(entry) && entry >= 0 ? entry : 0;
  return {
    calls_per_minute: count(value.calls_per_minute),
    changes_per_minute: count(value.changes_per_minute),
    read_chars_per_chat_hour: count(value.read_chars_per_chat_hour),
  };
}
