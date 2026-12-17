export interface UserRecord {
	id: string;
	oidc_sub: string;
	email?: string | null;
	name: string;
	avatar_url?: string | null;
	created_at: string;
	last_login_at: string;
}

export interface AuthState {
	authenticated: boolean;
	oidc_enabled: boolean;
	user?: UserRecord;
	scopes?: string[];
}

export interface AgentRecord {
	id: string;
	owner_user_id: string;
	name: string;
	workspace: string;
	model: string;
	agent_card: Record<string, unknown>;
	status: 'online' | 'offline' | string;
	last_seen_at: string;
	created_at: string;
}

export interface AgentSessionRecord {
	id: string;
	agent_id: string;
	owner_user_id: string;
	title?: string | null;
	created_at: string;
	updated_at: string;
}

export interface ApiTokenRecord {
	id: string;
	user_id: string;
	name: string;
	token_prefix: string;
	scopes: string;
	last_used_at?: string | null;
	expires_at?: string | null;
	revoked_at?: string | null;
	created_at: string;
}

export interface DeviceRequestInfo {
	user_code: string;
	client_name: string;
	scopes: string;
	status: string;
	expires_at: string;
}

export interface SubagentEdge {
	id: string;
	session_id: string;
	parent_agent_id: string;
	subagent_id: string;
	name: string;
	role: string;
	status: string;
	remote_url?: string | null;
	updated_at: string;
}

export interface ToolCallItem {
	id: string;
	title: string;
	kind: string;
	status: 'in_progress' | 'completed' | 'failed';
	rawInput?: unknown;
	output?: string;
}

export interface PermissionRequestItem {
	rpcId: string | number;
	sessionId: string;
	toolCallId: string;
	title: string;
	kind: string;
	rawInput?: unknown;
}

export interface ChatTurn {
	id: string;
	role: 'user' | 'assistant';
	text: string;
	thought?: string;
	toolCalls: ToolCallItem[];
	timestamp: Date;
}
