<script lang="ts">
	import '@ruckc/truss-ui/styles.css';
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { AppShell, Icon, Sidebar } from '@ruckc/truss-ui';
	import { authStore } from '#lib/auth.svelte.ts';

	let { children } = $props();

	onMount(() => {
		authStore.refresh();
	});

	const shellUser = $derived(
		authStore.state.authenticated && authStore.state.user
			? {
					name: authStore.state.user.name,
					email: authStore.state.user.email ?? authStore.state.user.oidc_sub,
					avatarUrl: authStore.state.user.avatar_url ?? null
				}
			: null
	);

	const navItems = [
		{ heading: 'Control Plane' },
		{ id: 'agents', label: 'Agents Fleet', icon: 'terminal' as const, href: '/' },
		{ id: 'tokens', label: 'API Tokens & A2A', icon: 'key' as const, href: '/tokens' }
	];

	const accountItems = [
		{
			label: 'API Tokens & A2A',
			icon: 'key' as const,
			onselect: () => void goto('/tokens')
		}
	];

	const activeNav = $derived(
		page.url.pathname.startsWith('/tokens') ? 'tokens' : 'agents'
	);

	async function handleSignOut() {
		await authStore.signOut();
		window.location.href = '/';
	}
</script>

{#snippet sidebarNav({ collapsed }: { collapsed: boolean })}
	<Sidebar items={navItems} active={activeNav} {collapsed} collapsible={false} />
{/snippet}

{#snippet brandMark()}
	<Icon name="terminal" />
{/snippet}

<AppShell
	name="Ruckus"
	brandHref="/"
	mark={brandMark}
	user={shellUser}
	signInHref="/auth/login"
	currentPath={page.url.pathname + page.url.search}
	{accountItems}
	onsignout={handleSignOut}
	sidebar={authStore.state.authenticated ? sidebarNav : undefined}
	navToggle={authStore.state.authenticated ? 'always' : false}
	peekOnHover
>
	{@render children()}
</AppShell>
