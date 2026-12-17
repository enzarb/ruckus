<script lang="ts">
	import {
		Band,
		Button,
		Callout,
		Card,
		Cluster,
		EmptyState,
		Eyebrow,
		Grid,
		Heading,
		Hero,
		IconTile,
		Page,
		Spinner,
		Stack,
		Tag,
		Text
	} from '@ruckc/truss-ui';
	import { Markdown } from '@ruckc/truss-markdown';
	import type { AgentRecord } from '#lib/types.ts';
	import { listAgents } from '#lib/api.ts';
	import { authStore } from '#lib/auth.svelte.ts';

	let agents = $state<AgentRecord[]>([]);
	let loadingAgents = $state(false);
	let error = $state<string | null>(null);

	async function loadAgents() {
		loadingAgents = true;
		error = null;
		try {
			agents = await listAgents();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			loadingAgents = false;
		}
	}

	$effect(() => {
		if (authStore.loaded && authStore.state.authenticated) {
			loadAgents();
		}
	});

	const origin = $derived(
		typeof window !== 'undefined' ? window.location.origin : 'https://ruckus.example.com'
	);

	const cliGuide = $derived(`\`\`\`bash
# 1. Generate a TOML config with env var interpolation & Qwen/OpenAI profiles
ruckus config init

# 2. Authenticate the CLI via RFC 8628 Device Flow
ruckus login --server ${origin}

# 3. Connect your local workspace agent to this control plane
ruckus connect --server ${origin}
\`\`\``);

	const capabilities = [
		{
			icon: 'code' as const,
			title: 'Core Harness & Qwen Support',
			tag: 'OpenAI-Compatible',
			description:
				'Streaming Rust agent loop with layered TOML configuration, environment variable interpolation, Qwen3 thinking blocks, and native Qwen3-Coder XML / Hermes JSON tool calling.'
		},
		{
			icon: 'edit' as const,
			title: 'Atomic Local Tools & Hashedit',
			tag: 'Hash-Verified',
			description:
				'Workspace-scoped file I/O, .gitignore-aware glob/grep, guarded shell execution, and 4-char content-hash anchored hashedit that rejects stale edits with fresh context.'
		},
		{
			icon: 'globe' as const,
			title: 'Web Fetch & Pluggable Search',
			tag: 'Tavily · Brave · SearXNG',
			description:
				'SSRF-protected HTML-to-Markdown web_fetch paired with a pluggable SearchProvider fallback chain across Tavily, Brave Search, and self-hosted SearXNG.'
		},
		{
			icon: 'terminal' as const,
			title: 'ACP over Stdio & WebSockets',
			tag: 'Editor & Remote Control',
			description:
				'Run locally in ACP-compatible editors with ruckus acp, or open an outbound WebSocket uplink via ruckus connect for live browser control and interactive tool approvals.'
		},
		{
			icon: 'share' as const,
			title: 'Subagents & A2A v1.0 Protocol',
			tag: 'Multi-Agent Coordination',
			description:
				'Spawn parallel local subagents with bidirectional mailboxes or delegate tasks to remote peers over Linux Foundation A2A (/.well-known/agent-card.json & JSON-RPC 2.0).'
		},
		{
			icon: 'shield' as const,
			title: 'Self-Hosted Auth & PGOP',
			tag: 'OIDC · Device Flow · Postgres',
			description:
				'OIDC + PKCE HttpOnly session cookies for the web UI, RFC 8628 CLI device approval, hashed Personal Access Tokens, OIDC JWT verification, and Postgres persistence via PGOP.'
		}
	];
</script>

{#if !authStore.loaded}
	<Band padding={10} size="md">
		<Cluster justify="center" align="center" gap={3}>
			<Spinner />
			<Text>Checking session...</Text>
		</Cluster>
	</Band>
{:else if !authStore.state.authenticated}
	<Band background="container" padding={9} size="lg">
		<Hero>
			{#snippet eyebrow()}
				<Eyebrow>Autonomous Coding Agent Platform</Eyebrow>
			{/snippet}
			{#snippet title()}
				Code locally. Coordinate everywhere.
			{/snippet}
			{#snippet lede()}
				<Text>
					Ruckus pairs a fast Rust agentic harness and hash-verified local tools with ACP remote
					control, A2A multi-agent coordination, and a self-hosted PostgreSQL control plane.
				</Text>
			{/snippet}
			{#snippet actions()}
				<Cluster gap={3}>
					<Button variant="filled" intent="primary" icon="sign-in" href="/auth/login" data-sveltekit-reload>
						Sign in with OIDC
					</Button>
				</Cluster>
			{/snippet}
		</Hero>
	</Band>

	<Band background="surface" padding={8} size="lg">
		<Stack gap={5}>
			<Stack gap={1}>
				<Eyebrow>Capabilities</Eyebrow>
				<Heading level={2} size="2xl">Built for local speed and remote orchestration</Heading>
			</Stack>

			<Grid min="280px" gap={4}>
				{#each capabilities as cap (cap.title)}
					<Card padding="md">
						<Stack gap={3}>
							<Cluster justify="between" align="center" gap={2}>
								<IconTile icon={cap.icon} />
								<Tag variant="outlined" size="sm">{cap.tag}</Tag>
							</Cluster>
							<Stack gap={1}>
								<Heading level={3} size="md">{cap.title}</Heading>
								<Text>{cap.description}</Text>
							</Stack>
						</Stack>
					</Card>
				{/each}
			</Grid>
		</Stack>
	</Band>

	<Band background="container" padding={8} size="lg">
		<Stack gap={4}>
			<Stack gap={1}>
				<Eyebrow>Quick Start</Eyebrow>
				<Heading level={2} size="xl">Attach your first workstation agent in seconds</Heading>
			</Stack>
			<Card padding="md">
				<Markdown text={cliGuide} />
			</Card>
		</Stack>
	</Band>
{:else}
	<Page title="Agents Fleet" subtitle="Connected local and remote Ruckus coding agents">
		{#snippet actions()}
			<Button variant="outlined" icon="refresh" onclick={loadAgents} loading={loadingAgents}>
				Refresh
			</Button>
		{/snippet}

		<Stack gap={4}>
			{#if error}
				<Callout intent="danger" title="Failed to load agents">{error}</Callout>
			{/if}

			{#if !loadingAgents && agents.length === 0}
				<EmptyState
					icon="terminal"
					title="No agents connected yet"
					description="Run ruckus connect on a workstation or runner to attach an agent over WebSockets."
				/>
				<Card>
					{#snippet header()}
						<Text>Connect a Local Agent</Text>
					{/snippet}
					<Markdown text={cliGuide} />
				</Card>
			{:else}
				<Grid min="300px" gap={3}>
					{#each agents as agent (agent.id)}
						<Card href={`/agents/${agent.id}`}>
							{#snippet header()}
								<Cluster justify="between" align="center" gap={2}>
									<Cluster gap={2} align="center">
										<IconTile icon="terminal" size="sm" />
										<Text>{agent.name}</Text>
									</Cluster>
									<Tag intent={agent.status === 'online' ? 'success' : 'neutral'} size="sm">
										{agent.status}
									</Tag>
								</Cluster>
							{/snippet}
							<Stack gap={2}>
								<Text mono>{agent.workspace}</Text>
								<Cluster gap={2}>
									<Tag variant="outlined" size="sm">{agent.model}</Tag>
									<Tag variant="outlined" size="sm">ACP + A2A</Tag>
								</Cluster>
							</Stack>
						</Card>
					{/each}
				</Grid>
			{/if}
		</Stack>
	</Page>
{/if}
