import type {
	ChatTurn,
	PermissionRequestItem,
	SubagentEdge,
	ToolCallItem
} from '#lib/types.ts';

interface PendingRpc {
	resolve: (val: unknown) => void;
	reject: (err: Error) => void;
}

export class AcpClient {
	connected = $state(false);
	busy = $state(false);
	error = $state<string | null>(null);
	sessionId = $state<string | null>(null);
	turns = $state<ChatTurn[]>([]);
	pendingPermissions = $state<PermissionRequestItem[]>([]);
	subagents = $state<SubagentEdge[]>([]);

	private ws: WebSocket | null = null;
	private nextId = 1;
	private pending = new Map<number, PendingRpc>();
	private agentId: string;

	constructor(agentId: string) {
		this.agentId = agentId;
	}

	connect(existingSessionId?: string): void {
		this.disconnect();
		const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
		const url = `${proto}//${window.location.host}/ws/client/${encodeURIComponent(this.agentId)}`;
		const ws = new WebSocket(url);
		this.ws = ws;

		ws.onopen = async () => {
			this.connected = true;
			this.error = null;
			try {
				await this.request('initialize', { protocolVersion: 1 });
				if (existingSessionId) {
					await this.request('session/load', { sessionId: existingSessionId });
					this.sessionId = existingSessionId;
				} else {
					const created = (await this.request('session/new', {})) as { sessionId: string };
					this.sessionId = created.sessionId;
				}
			} catch (err) {
				this.error = err instanceof Error ? err.message : String(err);
			}
		};

		ws.onmessage = (ev) => {
			try {
				const msg = JSON.parse(String(ev.data)) as Record<string, unknown>;
				this.handleIncoming(msg);
			} catch {
				// ignore malformed frame
			}
		};

		ws.onerror = () => {
			this.error = 'WebSocket connection error';
		};

		ws.onclose = () => {
			this.connected = false;
			this.busy = false;
			for (const [, p] of this.pending) {
				p.reject(new Error('WebSocket closed'));
			}
			this.pending.clear();
		};
	}

	disconnect(): void {
		if (this.ws) {
			this.ws.close();
			this.ws = null;
		}
		this.connected = false;
	}

	async sendPrompt(text: string): Promise<void> {
		if (!this.sessionId || !text.trim()) return;
		this.error = null;
		this.busy = true;

		this.turns.push({
			id: crypto.randomUUID(),
			role: 'user',
			text: text.trim(),
			toolCalls: [],
			timestamp: new Date()
		});
		this.turns.push({
			id: crypto.randomUUID(),
			role: 'assistant',
			text: '',
			thought: '',
			toolCalls: [],
			timestamp: new Date()
		});

		try {
			await this.request('session/prompt', {
				sessionId: this.sessionId,
				prompt: [{ type: 'text', text: text.trim() }]
			});
		} catch (err) {
			this.error = err instanceof Error ? err.message : String(err);
		} finally {
			this.busy = false;
		}
	}

	cancel(): void {
		if (!this.sessionId || !this.ws) return;
		this.ws.send(
			JSON.stringify({
				jsonrpc: '2.0',
				method: 'session/cancel',
				params: { sessionId: this.sessionId }
			})
		);
	}

	respondPermission(rpcId: string | number, allow: boolean): void {
		if (!this.ws) return;
		this.ws.send(
			JSON.stringify({
				jsonrpc: '2.0',
				id: rpcId,
				result: {
					outcome: {
						outcome: 'selected',
						optionId: allow ? 'allow_once' : 'reject_once'
					}
				}
			})
		);
		this.pendingPermissions = this.pendingPermissions.filter((p) => p.rpcId !== rpcId);
	}

	private request(method: string, params: Record<string, unknown>): Promise<unknown> {
		return new Promise((resolve, reject) => {
			if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
				reject(new Error('ACP WebSocket is not connected'));
				return;
			}
			const id = this.nextId++;
			this.pending.set(id, { resolve, reject });
			this.ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
		});
	}

	private handleIncoming(msg: Record<string, unknown>): void {
		// Response to one of our requests
		if ('id' in msg && !('method' in msg)) {
			const id = Number(msg.id);
			const entry = this.pending.get(id);
			if (entry) {
				this.pending.delete(id);
				if (msg.error && typeof msg.error === 'object') {
					const errObj = msg.error as { message?: string };
					entry.reject(new Error(errObj.message ?? 'ACP RPC error'));
				} else {
					entry.resolve(msg.result);
				}
			}
			return;
		}

		const method = msg.method as string | undefined;
		const params = (msg.params ?? {}) as Record<string, unknown>;

		// Inbound permission request from the remote agent
		if (method === 'session/request_permission' && 'id' in msg) {
			const toolCall = (params.toolCall ?? {}) as Record<string, unknown>;
			this.pendingPermissions.push({
				rpcId: msg.id as string | number,
				sessionId: String(params.sessionId ?? ''),
				toolCallId: String(toolCall.toolCallId ?? ''),
				title: String(toolCall.title ?? 'Tool approval required'),
				kind: String(toolCall.kind ?? 'tool'),
				rawInput: toolCall.rawInput
			});
			return;
		}

		if (method === 'session/update') {
			const update = (params.update ?? {}) as Record<string, unknown>;
			const kind = String(update.sessionUpdate ?? '');
			this.applySessionUpdate(kind, update);
		}
	}

	private ensureAssistantTurn(): ChatTurn {
		const last = this.turns[this.turns.length - 1];
		if (last && last.role === 'assistant') {
			return last;
		}
		const created: ChatTurn = {
			id: crypto.randomUUID(),
			role: 'assistant',
			text: '',
			thought: '',
			toolCalls: [],
			timestamp: new Date()
		};
		this.turns.push(created);
		return created;
	}

	private applySessionUpdate(kind: string, update: Record<string, unknown>): void {
		if (kind === 'user_message_chunk') {
			const text = String((update.content as { text?: string } | undefined)?.text ?? '');
			this.turns.push({
				id: crypto.randomUUID(),
				role: 'user',
				text,
				toolCalls: [],
				timestamp: new Date()
			});
			return;
		}

		if (kind === 'agent_message_chunk') {
			const turn = this.ensureAssistantTurn();
			const delta = String((update.content as { text?: string } | undefined)?.text ?? '');
			turn.text += delta;
			return;
		}

		if (kind === 'agent_thought_chunk') {
			const turn = this.ensureAssistantTurn();
			const delta = String((update.content as { text?: string } | undefined)?.text ?? '');
			turn.thought = (turn.thought ?? '') + delta;
			return;
		}

		if (kind === 'tool_call') {
			const turn = this.ensureAssistantTurn();
			const tc: ToolCallItem = {
				id: String(update.toolCallId ?? crypto.randomUUID()),
				title: String(update.title ?? 'tool'),
				kind: String(update.kind ?? 'tool'),
				status: 'in_progress',
				rawInput: update.rawInput
			};
			turn.toolCalls.push(tc);
			return;
		}

		if (kind === 'tool_call_update') {
			const turn = this.ensureAssistantTurn();
			const id = String(update.toolCallId ?? '');
			const existing = turn.toolCalls.find((t) => t.id === id);
			const contentArr = update.content as Array<{ content?: { text?: string } }> | undefined;
			const output = contentArr?.[0]?.content?.text;
			const status = update.status === 'failed' ? 'failed' : 'completed';
			if (existing) {
				existing.status = status;
				existing.output = output;
			} else {
				turn.toolCalls.push({
					id,
					title: String(update.title ?? 'tool'),
					kind: 'tool',
					status,
					output
				});
			}
			return;
		}

		if (kind === 'subagent_spawned') {
			const subId = String(update.subagentId ?? '');
			const edge: SubagentEdge = {
				id: subId,
				session_id: this.sessionId ?? '',
				parent_agent_id: String(update.parentAgentId ?? this.agentId),
				subagent_id: subId,
				name: String(update.name ?? subId),
				role: String(update.role ?? 'subagent'),
				status: 'running',
				remote_url: (update.remoteUrl as string | null | undefined) ?? null,
				updated_at: new Date().toISOString()
			};
			this.subagents = [...this.subagents.filter((s) => s.subagent_id !== subId), edge];
			return;
		}

		if (kind === 'subagent_status_changed') {
			const subId = String(update.subagentId ?? '');
			const status = String(update.status ?? 'completed');
			this.subagents = this.subagents.map((s) =>
				s.subagent_id === subId ? { ...s, status, updated_at: new Date().toISOString() } : s
			);
		}
	}
}
