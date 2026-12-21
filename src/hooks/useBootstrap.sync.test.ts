import { afterEach, describe, expect, it, vi } from 'vitest';
import type { EventCallback } from '@tauri-apps/api/event';
import type { BootstrapEnvironment, SettingsBroadcast } from './useBootstrap';
import type { PersistedSettings } from '../types';

const hooks = vi.hoisted(() => ({ effects: [] as Array<() => (() => void) | undefined>, init: (_v: boolean) => {} }));
vi.mock('react', async orig => ({
  ...await orig<typeof import('react')>(),
  useEffect: (fn: () => (() => void) | undefined) => hooks.effects.push(fn),
  useRef: (current: unknown) => ({ current }),
  useState: (value: boolean) => [value, hooks.init],
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => {}), Channel: class {} }));

const gate = <T,>() => {
  let resolve!: (v: T) => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
};
const flush = async () => { for (let i = 0; i < 16; i++) await Promise.resolve(); };
const CHANGED = 'transportal://settings-changed';
const REQUEST = 'transportal://settings-sync-request';

interface Win {
  store: BootstrapEnvironment['store'];
  initialized: boolean;
  cleanup: () => void;
  claims: Array<{ epoch: number; done: ReturnType<typeof gate<number>> }>;
  listeners: Array<{ name: string; cb: EventCallback<unknown>; active: boolean; reg: ReturnType<typeof gate<() => void>> }>;
  loads: Array<{ value: Partial<PersistedSettings>; done: ReturnType<typeof gate<Partial<PersistedSettings>>> }>;
  saves: Array<{ done: ReturnType<typeof gate<void>> }>;
}
interface Packet { sender: Win; name: string; payload: unknown; done: ReturnType<typeof gate<void>> }

class World {
  disk: Partial<PersistedSettings> = { targetLanguage: 'zh-CN' };
  windows: Win[] = [];
  packets: Packet[] = [];
  epochs = new Map<string, number>();

  async mount(writer: boolean, delayedClaim = false) {
    vi.resetModules();
    const { useBootstrap } = await import('./useBootstrap');
    const { useAppStore } = await import('../store/useAppStore');
    const win: Win = { store: useAppStore, initialized: false, cleanup: () => {}, claims: [], listeners: [], loads: [], saves: [] };
    this.windows.push(win);
    const env: BootstrapEnvironment = {
      store: useAppStore,
      invoke: async <T,>(cmd: string, args?: unknown) => {
        if (cmd !== 'settings_writer_epoch') return { engine: 'onnx', language: null } as T;
        const { writer: id } = args as { writer: string };
        const epoch = this.epochs.get(id) ?? (this.epochs.set(id, this.epochs.size + 1), this.epochs.size);
        if (!delayedClaim) return epoch as T;
        const done = gate<number>();
        win.claims.push({ epoch, done });
        return done.promise as Promise<T>;
      },
      listen: async <T,>(name: string, cb: EventCallback<T>) => {
        const reg = gate<() => void>();
        win.listeners.push({ name, cb: cb as EventCallback<unknown>, active: false, reg });
        return reg.promise;
      },
      emit: async <T,>(name: string, payload?: T) => {
        const done = gate<void>();
        this.packets.push({ sender: win, name, payload: structuredClone(payload), done });
        return done.promise;
      },
      loadSettings: async () => {
        const done = gate<Partial<PersistedSettings>>();
        win.loads.push({ value: structuredClone(this.disk), done });
        return done.promise;
      },
      saveSettings: async () => {
        const done = gate<void>();
        win.saves.push({ done });
        return done.promise;
      },
    };
    hooks.effects = [];
    hooks.init = v => { win.initialized = v; };
    useBootstrap(writer, env);
    win.cleanup = hooks.effects[0]()!;
    return win;
  }
  async install(w: Win) { const l = w.listeners[0]; l.active = true; l.reg.resolve(() => { l.active = false; }); await flush(); }
  async load(w: Win) { w.loads[0].done.resolve(w.loads[0].value); await flush(); }
  deliver(p: Packet) {
    for (const w of this.windows) {
      for (const l of w.listeners) if (l.active && l.name === p.name) l.cb({ event: p.name, id: 1, payload: structuredClone(p.payload) });
    }
  }
  async ack(p: Packet) { p.done.resolve(); await flush(); }
  latest(name = CHANGED) { return this.packets.filter(p => p.name === name).pop()!; }
  async writerReady() {
    const w = await this.mount(true); await this.install(w); await this.load(w);
    const init = this.latest(); this.deliver(init); await this.ack(init);
    expect(w.initialized).toBe(true);
    return w;
  }
  async sync(r: Win) {
    const q = this.packets.filter(p => p.sender === r && p.name === REQUEST).pop()!;
    this.deliver(q); await this.ack(q);
    const snap = this.latest(); this.deliver(snap); await this.ack(snap);
  }
  cleanup() { this.windows.forEach(w => w.cleanup()); }
}

const worlds: World[] = [];
const world = () => { const w = new World(); worlds.push(w); return w; };
afterEach(() => worlds.splice(0).forEach(w => w.cleanup()));

describe('multi-window settings sync handshake & writer epochs', () => {
  it('rejects unseen or late old-writer packets after replacement writer takes over', async () => {
    const w = world();
    const old = await w.writerReady();
    old.store.getState().setTargetLanguage('en');
    const delayed = w.latest();
    await w.ack(delayed);
    const reader = await w.mount(false); await w.install(reader);
    w.disk = { targetLanguage: 'ja' };
    const next = await w.writerReady();
    const current = w.latest();
    expect((delayed.payload as SettingsBroadcast).epoch).toBeLessThan((current.payload as SettingsBroadcast).epoch);

    // Delayed old packet and stale disk read cannot overwrite replacement writer.
    w.deliver(delayed); await w.load(reader);
    expect(reader.store.getState().targetLanguage).toBe('ja');
    expect(reader.initialized).toBe(true);

    // Even a still-live old writer callback with higher revision is rejected.
    old.store.getState().setTargetLanguage('en');
    const liveLate = w.latest(); w.deliver(liveLate); await w.ack(liveLate);
    expect(reader.store.getState().targetLanguage).toBe('ja');

    next.store.getState().setTargetLanguage('en');
    const fresh = w.latest(); w.deliver(fresh); await w.ack(fresh);
    expect(reader.store.getState().targetLanguage).toBe('en');
  });

  it('does not resume a disposed writer when its delayed epoch claim resolves', async () => {
    const w = world();
    const old = await w.mount(true, true); await w.install(old);
    old.cleanup(); await flush();
    const reader = await w.mount(false); await w.install(reader); await w.load(reader);
    w.disk = { targetLanguage: 'ja' }; await w.writerReady();
    old.claims[0].done.resolve(old.claims[0].epoch); await flush();
    expect(old.loads).toHaveLength(0);
    expect(w.packets.filter(p => p.sender === old)).toHaveLength(0);
    expect(reader.store.getState().targetLanguage).toBe('ja');
  });

  it('synchronizes reader when starting before writer or when file save fails', async () => {
    const w = world();
    const reader = await w.mount(false); await w.install(reader); await w.load(reader);
    const q = w.latest(REQUEST); w.deliver(q); await w.ack(q);
    expect(reader.initialized).toBe(false);

    w.disk = { targetLanguage: 'en' };
    const writer = await w.writerReady();
    expect(reader.store.getState().targetLanguage).toBe('en');
    expect(reader.initialized).toBe(true);

    writer.store.getState().setTargetLanguage('ja');
    const upd = w.latest(); w.deliver(upd); await w.ack(upd);
    writer.saves[0].done.reject(new Error('disk full')); await flush();
    expect(writer.store.getState().settingsError).toContain('disk full');

    const reader2 = await w.mount(false); await w.install(reader2); await w.load(reader2); await w.sync(reader2);
    expect(reader2.store.getState().targetLanguage).toBe('ja');
  });

  it('queues edits during initial emit and ignores reordered packets or post-dispose completions', async () => {
    const w = world();
    const writer = await w.mount(true); await w.install(writer); await w.load(writer);
    const initial = w.latest();
    writer.store.getState().setTargetLanguage('en');
    await w.ack(initial);
    const second = w.latest(); await w.ack(second);
    expect((second.payload as SettingsBroadcast).settings.targetLanguage).toBe('en');

    const reader = await w.mount(false); await w.install(reader);
    w.deliver(second); w.deliver(initial); await w.load(reader);
    expect(reader.store.getState().targetLanguage).toBe('en');

    reader.cleanup();
    reader.listeners[0].cb({ event: CHANGED, id: 2, payload: initial.payload });
    expect(reader.store.getState().targetLanguage).toBe('en');
  });

  it('stays uninitialized on dispose-before-listen or listener registration failure', async () => {
    const w = world();
    const disposed = await w.mount(false); disposed.cleanup(); await w.install(disposed);
    expect(disposed.loads).toHaveLength(0);
    expect(disposed.listeners[0].active).toBe(false);

    const failed = await w.mount(false);
    failed.listeners[0].reg.reject(new Error('listen failed')); await flush();
    expect(failed.initialized).toBe(false);
    expect(failed.store.getState().settingsError).toContain('listen failed');
  });
});
