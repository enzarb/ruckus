import type { AuthState } from '#lib/types.ts';
import { fetchAuthState, logout } from '#lib/api.ts';

class AuthStore {
	loaded = $state(false);
	state = $state<AuthState>({ authenticated: false, oidc_enabled: false });

	async refresh(): Promise<AuthState> {
		try {
			this.state = await fetchAuthState();
		} catch {
			this.state = { authenticated: false, oidc_enabled: false };
		} finally {
			this.loaded = true;
		}
		return this.state;
	}

	async signOut(): Promise<void> {
		await logout();
		this.state = { authenticated: false, oidc_enabled: this.state.oidc_enabled };
	}
}

export const authStore = new AuthStore();
