import { defineConfig } from 'vite';

// transformers.js loads ONNX Runtime's WebAssembly from jsDelivr at runtime (at the
// exact version it was built against), so the copy Vite finds in the package is
// never fetched. Leave it out: at 27 MB it is also over Cloudflare's per-file limit.
const dropUnusedOrtWasm = {
  name: 'drop-unused-ort-wasm',
  generateBundle(_, bundle) {
    for (const name of Object.keys(bundle)) if (/ort-wasm.*\.wasm$/.test(name)) delete bundle[name];
  },
};

export default defineConfig({
  build: { target: 'es2022', chunkSizeWarningLimit: 1500 },
  worker: { format: 'es', plugins: () => [dropUnusedOrtWasm] },
  plugins: [dropUnusedOrtWasm],
  optimizeDeps: { exclude: ['@huggingface/transformers'] },
});
