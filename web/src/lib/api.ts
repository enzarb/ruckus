import type {
	AgentRecord,
	AgentSessionRecord,
	ApiTokenRecord,
	AuthState,
	DeviceRequestInfo,
	SubagentEdge
} from '#lib/types.ts';

async function apiJson<T>(path: string, init?: RequestInit): Promise<T> {
	const resp = await fetch(path, {
		credentials: 'include',
		headers: {
			'Content-Type': 'application/json',
			...(init?.headers ?? {})
		},
		...init
	});
	if (!resp.ok) {
		const text = await resp.text();
		throw new Error(`${resp.status} ${resp.statusText}: ${text}`);
	}
	return (await resp.json()) as T;
}

export async function fetchAuthState(): Promise<AuthState> {
	const resp = await fetch('/auth/me', { credentials: 'include' });
	const data = (await resp.json()) as AuthState;
	return data;
}

export async function logout(): Promise<void> {
	await fetch('/auth/logout', { method: 'POST', credentials: 'include' });
}

export async function listAgents(): Promise<AgentRecord[]> {
	const res = await apiJson<{ agents: AgentRecord[] }>('/api/v1/agents');
	return res.agents;
}

export async function getAgent(agentId: string): Promise<AgentRecord> {
	return apiJson<AgentRecord>(`/api/v1/agents/${encodeURIComponent(agentId)}`);
}

export async function listAgentSessions(agentId: string): Promise<AgentSessionRecord[]> {
	const res = await apiJson<{ sessions: AgentSessionRecord[] }>(
		`/api/v1/agents/${encodeURIComponent(agentId)}/sessions`
	);
	return res.sessions;
}

export async function listSessionSubagents(sessionId: string): Promise<SubagentEdge[]> {
	const res = await apiJson<{ subagents: SubagentEdge[] }>(
		`/api/v1/sessions/${encodeURIComponent(sessionId)}/subagents`
	);
	return res.subagents;
}

export async function listTokens(): Promise<ApiTokenRecord[]> {
	const res = await apiJson<{ tokens: ApiTokenRecord[] }>('/api/v1/tokens');
	return res.tokens;
}

export async function createToken(
	name: string,
	scopes = 'agent:connect api:read api:write a2a:invoke',
	expiresInDays?: number
): Promise<{ token: string; record: ApiTokenRecord }> {
	return apiJson<{ token: string; record: ApiTokenRecord }>('/api/v1/tokens', {
		method: 'POST',
		body: JSON.stringify({
			name,
			scopes,
			expires_in_days: expiresInDays ?? null
		})
	});
}

export async function revokeToken(tokenId: string): Promise<void> {
	await apiJson(`/api/v1/tokens/${encodeURIComponent(tokenId)}`, {
		method: 'DELETE'
	});
}

export async function inspectDeviceCode(userCode: string): Promise<DeviceRequestInfo> {
	return apiJson<DeviceRequestInfo>(`/api/v1/auth/device/${encodeURIComponent(userCode)}`);
}

export async function approveDeviceCode(userCode: string): Promise<void> {
	await apiJson(`/api/v1/auth/device/${encodeURIComponent(userCode)}/approve`, {
		method: 'POST'
	});
}

export async function denyDeviceCode(userCode: string): Promise<void> {
	await apiJson(`/api/v1/auth/device/${encodeURIComponent(userCode)}/deny`, {
		method: 'POST'
	});
}
