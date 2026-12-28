// The engine on a thread of its own, so that no search holds up the page. A call is
// [number, name, arguments], its answer [number, value, milliseconds].
import { open } from './engine.js';
const engine = open(fetch('engine.wasm'));
onmessage = async ({ data: [n, name, args] }) => {
  try {
    const e = await engine, began = performance.now(), value = e[name](...args);
    postMessage([n, value, performance.now() - began]);
  } catch (e) { postMessage([n, null, 0, e.message]); }
};
