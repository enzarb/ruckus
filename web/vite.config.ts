import { sveltekit } from '@sveltejs/kit/vite';
import adapter from '@sveltejs/adapter-node';
import { defineConfig, loadEnv } from 'vite';

export default defineConfig(({ mode }) => {
	const env = loadEnv(mode, '.', '');
	const backendTarget = env.RUCKUS_SERVER_URL || 'http://127.0.0.1:8080';
	const hmrClientPort = env.VITE_HMR_CLIENT_PORT ? Number(env.VITE_HMR_CLIENT_PORT) : undefined;

	return {
		plugins: [
			sveltekit({
				adapter: adapter()
			})
		],
		server: {
			allowedHosts: true,
			hmr: hmrClientPort ? { clientPort: hmrClientPort } : undefined,
			proxy: {
				'/api': { target: backendTarget, changeOrigin: true },
				'/auth': { target: backendTarget, changeOrigin: true },
				'/a2a': { target: backendTarget, changeOrigin: true },
				'/healthz': { target: backendTarget, changeOrigin: true },
				'/ws': { target: backendTarget, ws: true, changeOrigin: true }
			}
		}
	};
});
