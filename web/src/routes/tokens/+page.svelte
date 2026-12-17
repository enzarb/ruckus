<script lang="ts">
	import { onMount } from 'svelte';
	import {
		Button,
		Callout,
		Card,
		Cluster,
		CopyButton,
		Input,
		Page,
		Stack,
		Tag,
		Text
	} from '@ruckc/truss-ui';
	import { Markdown } from '@ruckc/truss-markdown';
	import type { ApiTokenRecord } from '#lib/types.ts';
	import { createToken, listTokens, revokeToken } from '#lib/api.ts';

	let tokens = $state<ApiTokenRecord[]>([]);
	let name = $state('');
	let createdSecret = $state<string | null>(null);
	let error = $state<string | null>(null);
	let busy = $state(false);

	async function refresh() {
		try {
			tokens = await listTokens();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		}
	}

	onMount(() => {
		refresh();
	});

	async function handleCreate() {
		if (!name.trim()) return;
		busy = true;
		error = null;
		try {
			const res = await createToken(name.trim());
			createdSecret = res.token;
			name = '';
			await refresh();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			busy = false;
		}
	}

	async function handleRevoke(id: string) {
		busy = true;
		error = null;
		try {
			await revokeToken(id);
			await refresh();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			busy = false;
		}
	}

	const apiExample = `\`\`\`bash
# Invoke a connected Ruckus agent via A2A JSON-RPC 2.0 (using a PAT or OIDC Bearer JWT)
curl -X POST https://ruckus.example.com/a2a/<AGENT_ID>/v1 \\
  -H "Authorization: Bearer <TOKEN>" \\
  -H "Content-Type: application/json" \\
  -d '{
    "jsonrpc": "2.0",
    "id": "1",
    "method": "SendMessage",
    "params": {
      "message": {
        "role": "user",
        "parts": [{ "kind": "text", "text": "Summarize recent changes" }]
      }
    }
  }'
\`\`\``;
</script>

<Page
	title="API Tokens & A2A Gateway"
	subtitle="Create Personal Access Tokens for external apps, CI pipelines, and A2A peer agents"
>
	<Stack gap={4}>
		{#if error}
			<Callout intent="danger" title="Error">{error}</Callout>
		{/if}

		{#if createdSecret}
			<Callout intent="success" title="Token created — copy it now (shown only once)">
				<Cluster gap={2} align="center">
					<Text mono>{createdSecret}</Text>
					<CopyButton text={createdSecret} />
				</Cluster>
			</Callout>
		{/if}

		<Card>
			{#snippet header()}
				<Text>New Personal Access Token</Text>
			{/snippet}
			<Stack gap={3}>
				<Input label="Token Name" placeholder="ci-runner or peer-agent" bind:value={name} />
				<Cluster>
					<Button variant="filled" intent="primary" onclick={handleCreate} loading={busy}>
						Create Token
					</Button>
				</Cluster>
			</Stack>
		</Card>

		<Card>
			{#snippet header()}
				<Text>Existing Tokens</Text>
			{/snippet}
			<Stack gap={2}>
				{#if tokens.length === 0}
					<Text>No API tokens created yet.</Text>
				{:else}
					{#each tokens as tok (tok.id)}
						<Cluster justify="between" align="center" gap={2}>
							<Stack gap={1}>
								<Cluster gap={2} align="center">
									<Text>{tok.name}</Text>
									<Tag variant="outlined" size="sm">{tok.token_prefix}...</Tag>
									{#if tok.revoked_at}
										<Tag intent="danger" size="sm">Revoked</Tag>
									{:else}
										<Tag intent="success" size="sm">Active</Tag>
									{/if}
								</Cluster>
								<Text mono>{tok.scopes}</Text>
							</Stack>
							{#if !tok.revoked_at}
								<Button
									variant="outlined"
									intent="danger"
									size="sm"
									onclick={() => handleRevoke(tok.id)}
								>
									Revoke
								</Button>
							{/if}
						</Cluster>
					{/each}
				{/if}
			</Stack>
		</Card>

		<Card>
			{#snippet header()}
				<Text>Calling Ruckus Agents from External Apps</Text>
			{/snippet}
			<Markdown text={apiExample} />
		</Card>
	</Stack>
</Page>
