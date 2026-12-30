import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

function manualChunks(id) {
  if (!id.includes('node_modules')) return undefined;

  // ── React core must be isolated first (no other chunk should import before it) ──
  // Match the exact package paths to avoid catching react-query, react-virtual, etc.
  if (
    /node_modules\/react\//.test(id) ||
    /node_modules\/react-dom\//.test(id) ||
    /node_modules\/scheduler\//.test(id) ||
    /node_modules\/react-is\//.test(id)
  ) {
    return 'react-vendor';
  }

  // ── CodeMirror / Lezer editor stack ──
  if (
    id.includes('@codemirror/') ||
    id.includes('@uiw/') ||
    id.includes('codemirror') ||
    id.includes('@lezer/')
  ) {
    return 'editor-vendor';
  }

  // ── Tauri APIs ──
  if (id.includes('@tauri-apps/')) {
    return 'tauri-vendor';
  }

  // ── TanStack Virtual (no React dependency loop — it imports react, which is already chunked) ──
  if (id.includes('@tanstack/react-virtual') || id.includes('@tanstack/virtual-core')) {
    return 'virtualization-vendor';
  }

  // ── Everything else (including @tanstack/react-query, zustand, immer, etc.) ──
  return 'vendor';
}


export default defineConfig(({ command, mode }) => {
  const isProdBuild = command === 'build' && mode !== 'development';
  const isBuild = command === 'build';
  return {
    // Relative asset URLs are required for packaged desktop builds (portable/installed).
    // Absolute "/assets/..." paths can resolve to an empty origin in WebView and cause blank screens.
    base: isBuild ? './' : '/',
    plugins: [react()],
    build: {
      outDir: 'dist',
      emptyOutDir: true,
      // Suppress the large-chunk warning: pdf.worker (~2.1 MB), editor-vendor (~1 MB), and
      // vendor (~2.2 MB) are legitimately large third-party deps, already split into named chunks.
      chunkSizeWarningLimit: 3000,
      // Keep output compatible with older WebView2 runtimes (Windows) and older WebKitGTK (Linux, Ubuntu 22.04).
      target: ['chrome88', 'safari15'],
      cssMinify: 'lightningcss',
      rollupOptions: {
        // The main window, and the windows files open in.
        input: ['index.html', 'files.html'],
        output: {
          // Keep stable manual chunk groups, but let Vite hash filenames to prevent stale WebView cache black screens.
          manualChunks,
        },
      },
    },
    // Production builds drop console/debugger for smaller, cleaner bundles.
    esbuild: {
      drop: isProdBuild ? ['console', 'debugger'] : [],
    },
    server: {
      host: '127.0.0.1',
      port: 1420,
      strictPort: true,
    },
  };
});
