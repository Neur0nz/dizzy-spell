// Loads the search engine (crates/web) and gives it what it asks of a system: the time, random
// numbers and somewhere to write a panic. There are no files and no folders.
export async function open(source) {
  let wasm;
  const mem = () => new DataView(wasm.memory.buffer);
  const NONE = 8, NO_SYSTEM = 52; // EBADF, ENOSYS
  const has = {
    clock_time_get(clock, _, at) {
      const ms = clock === 0 ? Date.now() : performance.now();
      mem().setBigUint64(at, BigInt(Math.round(ms * 1e6)), true);
      return 0;
    },
    random_get(at, n) {
      crypto.getRandomValues(new Uint8Array(wasm.memory.buffer, at, n));
      return 0;
    },
    environ_sizes_get(count, size) { mem().setUint32(count, 0, true); mem().setUint32(size, 0, true); return 0; },
    environ_get: () => 0,
    sched_yield: () => 0,
    fd_prestat_get: () => NONE,
    fd_write(_, parts, n, wrote) {
      let all = 0, text = '';
      for (let i = 0; i < n; i++) {
        const at = mem().getUint32(parts + 8 * i, true), len = mem().getUint32(parts + 8 * i + 4, true);
        text += new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, at, len).slice());
        all += len;
      }
      console.error(text);
      mem().setUint32(wrote, all, true);
      return 0;
    },
    proc_exit(code) { throw new Error(`the engine ended with ${code}`); },
  };
  const system = new Proxy(has, { get: (h, name) => h[name] ?? (() => NO_SYSTEM) });
  const module = source instanceof WebAssembly.Module ? source : await WebAssembly.compileStreaming(source);
  const imports = {};
  for (const i of WebAssembly.Module.imports(module)) (imports[i.module] ??= {})[i.name] = system[i.name];
  wasm = (await WebAssembly.instantiate(module, imports)).exports;
  wasm._initialize();

  const give = bytes => {
    const at = wasm.room(bytes.length); // first: it may move the memory
    new Uint8Array(wasm.memory.buffer, at, bytes.length).set(bytes);
  };
  const say = text => give(new TextEncoder().encode(text));
  const ORDERS = ['name', 'path', 'size', 'modified', 'type'];
  return {
    make: (n, seed = 1) => wasm.make(n, seed),
    load(list) { give(list); return wasm.load(); },
    search(text, { by = 'name', descending = false, offset = 0, limit = 50 } = {}) {
      say(text);
      const n = wasm.search(ORDERS.indexOf(by), +descending, offset, limit);
      return JSON.parse(new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, wasm.at(), n)));
    },
    put(path, size) { say(path); return wasm.change(size) === 1; },
    remove(path) { say(path); return wasm.change(-1) === 1; },
    memory: () => wasm.memory.buffer.byteLength,
  };
}
