<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { page } from '$app/state';
	import {
		Button,
		Callout,
		Card,
		Cluster,
		Divider,
		Page,
		Stack,
		Tag,
		Text
	} from '@ruckc/truss-ui';
	import { ChatComposer, ChatMessage, ChatThread, ToolCall } from '@ruckc/truss-chat';
	import { Graph } from '@ruckc/truss-graph';
	import type { GraphEdge, GraphNode, NodeKind } from '@ruckc/truss-graph';
	import type { AgentRecord } from '#lib/types.ts';
	import { getAgent } from '#lib/api.ts';
	import { AcpClient } from '#lib/acp.svelte.ts';

	const agentId = $derived(page.params.id ?? '');
	let agent = $state<AgentRecord | null>(null);
	let loadError = $state<string | null>(null);
	let draft = $state('');
	let client = $state<AcpClient | null>(null);

	onMount(async () => {
		try {
			agent = await getAgent(agentId);
			const acp = new AcpClient(agentId);
			acp.connect();
			client = acp;
		} catch (e) {
			loadError = e instanceof Error ? e.message : String(e);
		}
	});

	onDestroy(() => {
		client?.disconnect();
	});

	function statusToNodeKind(status: string): NodeKind {
		if (status === 'completed') return 'success';
		if (status === 'failed') return 'danger';
		if (status === 'running') return 'primary';
		return 'neutral';
	}

	const graphNodes = $derived.by<GraphNode[]>(() => {
		const root: GraphNode = {
			id: agentId,
			x: 40,
			y: 120,
			label: agent?.name ?? 'Root Agent',
			subtitle: agent?.model ?? 'coding-agent',
			kind: client?.connected ? 'success' : 'neutral'
		};
		const subs = client?.subagents ?? [];
		const childNodes: GraphNode[] = subs.map((s, idx) => ({
			id: s.subagent_id,
			x: 320,
			y: 40 + idx * 100,
			label: s.name,
			subtitle: s.remote_url ? `A2A: ${s.role}` : s.role,
			kind: statusToNodeKind(s.status)
		}));
		return [root, ...childNodes];
	});

	const graphEdges = $derived.by<GraphEdge[]>(() => {
		const subs = client?.subagents ?? [];
		return subs.map((s) => ({
			id: `e-${s.parent_agent_id}-${s.subagent_id}`,
			from: s.parent_agent_id,
			to: s.subagent_id,
			label: s.remote_url ? 'A2A' : s.status,
			kind: statusToNodeKind(s.status),
			animated: s.status === 'running'
		}));
	});

	async function handleSend(text: string) {
		if (!client) return;
		await client.sendPrompt(text);
	}
</script>

<Page
	title={agent?.name ?? 'Agent Console'}
	subtitle={agent ? `${agent.workspace} · ${agent.model}` : agentId}
>
	{#snippet meta()}
		<Tag intent={client?.connected ? 'success' : 'warning'} size="sm">
			{client?.connected ? 'ACP Connected' : 'Connecting...'}
		</Tag>
	{/snippet}

	{#snippet actions()}
		<Button variant="outlined" href="/">Back to Fleet</Button>
	{/snippet}

	<Stack gap={4}>
		{#if loadError}
			<Callout intent="danger" title="Error loading agent">{loadError}</Callout>
		{/if}
		{#if client?.error}
			<Callout intent="danger" title="ACP Session Error">{client.error}</Callout>
		{/if}

		{#if client && client.pendingPermissions.length > 0}
			<Stack gap={2}>
				{#each client.pendingPermissions as perm (perm.rpcId)}
					<Callout intent="warning" title={`Approval requested: ${perm.kind}`}>
						<Stack gap={2}>
							<Text>{perm.title}</Text>
							{#if perm.rawInput}
								<Text mono>{JSON.stringify(perm.rawInput)}</Text>
							{/if}
							<Cluster gap={2}>
								<Button
									variant="filled"
									intent="primary"
									size="sm"
									onclick={() => client?.respondPermission(perm.rpcId, true)}
								>
									Allow
								</Button>
								<Button
									variant="outlined"
									intent="danger"
									size="sm"
									onclick={() => client?.respondPermission(perm.rpcId, false)}
								>
									Deny
								</Button>
							</Cluster>
						</Stack>
					</Callout>
				{/each}
			</Stack>
		{/if}

		<Card padding="md">
			{#snippet header()}
				<Cluster justify="between" align="center">
					<Text>ACP Live Session</Text>
					{#if client?.sessionId}
						<Text mono>{client.sessionId}</Text>
					{/if}
				</Cluster>
			{/snippet}

			<Stack gap={3}>
				<div style="min-height: 360px; max-height: 540px; display: flex; flex-direction: column;">
					<ChatThread>
						{#each client?.turns ?? [] as turn, idx (turn.id)}
							<ChatMessage
								role={turn.role}
								text={turn.text}
								reasoning={turn.thought || undefined}
								streaming={Boolean(
									client?.busy &&
										turn.role === 'assistant' &&
										idx === (client?.turns.length ?? 0) - 1
								)}
							>
								{#snippet tools()}
									{#each turn.toolCalls as tc (tc.id)}
										<ToolCall
											name={tc.title}
											status={tc.status}
											input={tc.rawInput}
											output={tc.output}
										/>
									{/each}
								{/snippet}
							</ChatMessage>
						{/each}
					</ChatThread>
				</div>

				<Divider />

				<ChatComposer
					bind:value={draft}
					busy={client?.busy ?? false}
					disabled={!client?.connected}
					placeholder="Ask Ruckus to inspect code, edit with hashedit, run tests, or spawn subagents..."
					onsend={handleSend}
					onstop={() => client?.cancel()}
				/>
			</Stack>
		</Card>

		<Card padding="md">
			{#snippet header()}
				<Cluster justify="between" align="center">
					<Text>Subagent &amp; A2A Coordination Graph</Text>
					<Tag variant="outlined" size="sm">
						{(client?.subagents.length ?? 0)} subagent(s)
					</Tag>
				</Cluster>
			{/snippet}

			<Graph
				nodes={graphNodes}
				edges={graphEdges}
				direction="LR"
				layout="layered"
				height={280}
				fitOnMount
				legend
			/>
		</Card>
	</Stack>
</Page>
