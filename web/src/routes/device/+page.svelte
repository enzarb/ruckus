<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import {
		Button,
		Callout,
		Card,
		Cluster,
		Input,
		Page,
		Stack,
		Tag,
		Text
	} from '@ruckc/truss-ui';
	import type { AuthState, DeviceRequestInfo } from '#lib/types.ts';
	import {
		approveDeviceCode,
		denyDeviceCode,
		fetchAuthState,
		inspectDeviceCode
	} from '#lib/api.ts';

	let auth = $state<AuthState | null>(null);
	let userCode = $state('');
	let deviceInfo = $state<DeviceRequestInfo | null>(null);
	let statusMsg = $state<string | null>(null);
	let error = $state<string | null>(null);
	let busy = $state(false);

	onMount(async () => {
		const fromUrl = page.url.searchParams.get('user_code');
		if (fromUrl) userCode = fromUrl;
		try {
			auth = await fetchAuthState();
			if (auth.authenticated && userCode) {
				await lookup();
			}
		} catch {
			auth = { authenticated: false, oidc_enabled: false };
		}
	});

	async function lookup() {
		if (!userCode.trim()) return;
		busy = true;
		error = null;
		statusMsg = null;
		try {
			deviceInfo = await inspectDeviceCode(userCode.trim());
		} catch (e) {
			deviceInfo = null;
			error = e instanceof Error ? e.message : String(e);
		} finally {
			busy = false;
		}
	}

	async function approve() {
		busy = true;
		error = null;
		try {
			await approveDeviceCode(userCode.trim());
			statusMsg = 'Device approved! You can return to your terminal now.';
			if (deviceInfo) deviceInfo = { ...deviceInfo, status: 'approved' };
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			busy = false;
		}
	}

	async function deny() {
		busy = true;
		error = null;
		try {
			await denyDeviceCode(userCode.trim());
			statusMsg = 'Device authorization denied.';
			if (deviceInfo) deviceInfo = { ...deviceInfo, status: 'denied' };
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			busy = false;
		}
	}
</script>

<Page
	title="Approve CLI Device"
	subtitle="RFC 8628 device authorization for ruckus login and ruckus connect"
>
	<Stack gap={4}>
		{#if auth && !auth.authenticated}
			<Callout intent="primary" title="Sign in required">
				<Stack gap={2}>
					<Text>Sign in via OIDC first to authorize your CLI device.</Text>
					<Button
						variant="filled"
						intent="primary"
						href={`/auth/login?return_to=${encodeURIComponent(page.url.pathname + page.url.search)}`}
					>
						Sign in with OIDC
					</Button>
				</Stack>
			</Callout>
		{:else}
			<Card>
				<Stack gap={3}>
					<Input
						label="User Code"
						placeholder="ABCD-EFGH"
						mono
						bind:value={userCode}
					/>
					<Cluster gap={2}>
						<Button variant="filled" intent="primary" onclick={lookup} loading={busy}>
							Look up code
						</Button>
					</Cluster>
				</Stack>
			</Card>

			{#if error}
				<Callout intent="danger" title="Device Lookup Error">{error}</Callout>
			{/if}

			{#if statusMsg}
				<Callout intent="success" title="Updated">{statusMsg}</Callout>
			{/if}

			{#if deviceInfo}
				{const info = $derived(deviceInfo)}
				<Card>
					{#snippet header()}
						<Cluster justify="between" align="center">
							<Text>{info.client_name}</Text>
							<Tag
								intent={info.status === 'pending'
									? 'warning'
									: info.status === 'approved'
										? 'success'
										: 'danger'}
								size="sm"
							>
								{info.status}
							</Tag>
						</Cluster>
					{/snippet}
					<Stack gap={3}>
						<Text mono>Code: {info.user_code}</Text>
						<Text>Requested scopes: {info.scopes}</Text>
						{#if info.status === 'pending'}
							<Cluster gap={2}>
								<Button variant="filled" intent="primary" onclick={approve} loading={busy}>
									Approve Device
								</Button>
								<Button variant="outlined" intent="danger" onclick={deny} loading={busy}>
									Deny
								</Button>
							</Cluster>
						{/if}
					</Stack>
				</Card>
			{/if}
		{/if}
	</Stack>
</Page>
