/*
 * QM <-> Pacgate API contract (Phase 2 collaboration runtime).
 *
 * Source of truth for endpoint alignment:
 * - pacgate-ai/crates/pacgate-api/src/lib.rs
 * - pacgate-ai/crates/pacgate-api/src/workflows.rs
 * - pacgate-ai/crates/pacgate-api/src/auth.rs
 * - pacgate-ai/crates/pacgate-api/src/matters.rs
 */

export type UuidString = string;

export interface ApiErrorBody {
  error: {
    code: "bad_request" | "not_found" | "internal_error" | "unauthorized" | string;
    message: string;
  };
}

export class PacgateHttpError extends Error {
  constructor(
    public readonly status: number,
    public readonly body: ApiErrorBody | unknown,
    message = "Pacgate API request failed"
  ) {
    super(message);
  }
}

export interface LoginRequest {
  email: string;
  password: string;
}

export interface LoginResponse {
  token: string;
  user_id: string;
  tenant_id: string;
  role: string;
  soul_id: string | null;
  expires_in: number;
}

export interface MeResponse {
  user_id: string;
  tenant_id: string;
  role: string;
  system_role: string;
  soul_id: string | null;
}

export interface CreateMatterRequest {
  name: string;
  description?: string;
  external_key?: string;
  persona_id?: UuidString;
}

export interface Matter {
  id: UuidString;
  tenant_id: UuidString;
  name: string;
  description: string | null;
  external_key: string | null;
  persona_id: UuidString | null;
  created_by: UuidString;
  created_at: string;
  updated_at: string;
}

export type MatterMemoryRecord = Record<string, unknown>;

export interface WorkflowSummary {
  id: UuidString;
  name: string;
  description: string;
  category: string;
  step_count: number;
}

export interface WorkflowStepDetail {
  name: string;
  description: string;
  tool: string;
}

export interface WorkflowDetail {
  id: UuidString;
  name: string;
  description: string;
  category: string;
  steps: WorkflowStepDetail[];
}

export interface WorkflowCategoryInfo {
  category: string;
  workflow_count: number;
}

export interface ExecuteWorkflowRequest {
  matter_id: UuidString;
  persona_id?: UuidString;
}

export interface CitationRef {
  source_id: string;
  source_type: string;
  quote: string;
  location?: string;
  confidence?: number;
}

export interface ExecuteStepResult {
  step_name: string;
  tool: string;
  content: string | null;
  citations: CitationRef[];
  tools_used: string[];
  /**
   * The subset of `tools_used` whose call RETURNED AN ERROR.
   *
   * `tools_used` is recorded before dispatch, so it reports what was attempted, not
   * what worked. A step whose only `generate_docx` call failed still has content and
   * `error: null`, so this is the only field that distinguishes it from a real result.
   * Absent when nothing failed.
   */
  tools_failed?: string[];
  /**
   * The step's tools ran but the agent loop hit its tool-call round cap before the
   * model wrote a closing summary. Side effects are real; only the narration is
   * missing.
   */
  max_rounds_reached: boolean;
  /**
   * Why this step failed. Absent on a successful step.
   *
   * A step failure no longer fails the whole request, so `content: null` alone does
   * not tell you whether the step was quiet or broken. This does.
   */
  error?: string | null;
  /**
   * The step declared a tool and the turn never called it, even after the one
   * bounded retry with the offered tools restricted to that tool.
   *
   * A step that declares `generate_docx` and answers in prose has `content: null`
   * and `error` set, and the workflow stops at it, so the status stays 200 while
   * `delivered` is false. Treat this as a failure for document steps.
   */
  declared_tool_missing: boolean;
}

export interface ExecuteWorkflowResponse {
  workflow_name: string;
  steps: ExecuteStepResult[];
  final_content: string | null;
  /** At least one step hit its tool-round cap. */
  round_capped: boolean;
  /** At least one step reported an error. A 200 does not imply success. */
  failed: boolean;
  /**
   * At least one step produced usable output. A run can be `failed: false` and still
   * have delivered nothing, when every step answered in prose instead of using its tool.
   *
   * This also excludes a step whose declared tool was CALLED AND FAILED. That case has
   * content and no `error`, so treating "a tool was attempted" as delivery would report
   * a document that was never produced.
   */
  delivered: boolean;
  /** Steps the workflow declares. */
  steps_total: number;
  /** Steps that actually ran. Less than `steps_total` means it stopped early. */
  steps_started: number;
}

export interface ListWorkflowsQuery {
  category?: string;
  search?: string;
}

export interface QmPacgateGateway {
  login(input: LoginRequest): Promise<LoginResponse>;
  me(token: string): Promise<MeResponse>;

  createMatter(token: string, input: CreateMatterRequest): Promise<Matter>;
  listMatters(token: string): Promise<Matter[]>;
  getMatterMemory(token: string, matterId: UuidString): Promise<MatterMemoryRecord>;
  saveMatterMemory(
    token: string,
    matterId: UuidString,
    memory: MatterMemoryRecord
  ): Promise<MatterMemoryRecord>;

  listWorkflows(token: string, query?: ListWorkflowsQuery): Promise<WorkflowSummary[]>;
  listWorkflowCategories(token: string): Promise<WorkflowCategoryInfo[]>;
  getWorkflow(token: string, workflowId: UuidString): Promise<WorkflowDetail>;
  executeWorkflow(
    token: string,
    workflowId: UuidString,
    input: ExecuteWorkflowRequest
  ): Promise<ExecuteWorkflowResponse>;
}

function buildQuery(query?: Record<string, string | undefined>): string {
  if (!query) return "";
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v && v.trim() !== "") params.set(k, v);
  }
  const text = params.toString();
  return text ? `?${text}` : "";
}

export class HttpQmPacgateGateway implements QmPacgateGateway {
  constructor(private readonly baseUrl: string, private readonly fetchImpl: typeof fetch = fetch) {}

  private async request<T>(
    path: string,
    init: RequestInit,
    token?: string
  ): Promise<T> {
    const headers = new Headers(init.headers ?? {});
    headers.set("Content-Type", "application/json");
    if (token) headers.set("Authorization", `Bearer ${token}`);

    const res = await this.fetchImpl(`${this.baseUrl}${path}`, {
      ...init,
      headers,
    });

    const json = await res.json().catch(() => undefined);
    if (!res.ok) {
      throw new PacgateHttpError(res.status, json, `HTTP ${res.status} ${path}`);
    }
    return json as T;
  }

  login(input: LoginRequest): Promise<LoginResponse> {
    return this.request<LoginResponse>("/api/auth/login", {
      method: "POST",
      body: JSON.stringify(input),
    });
  }

  me(token: string): Promise<MeResponse> {
    return this.request<MeResponse>("/api/auth/me", { method: "GET" }, token);
  }

  createMatter(token: string, input: CreateMatterRequest): Promise<Matter> {
    return this.request<Matter>(
      "/api/matters",
      { method: "POST", body: JSON.stringify(input) },
      token
    );
  }

  listMatters(token: string): Promise<Matter[]> {
    return this.request<Matter[]>("/api/matters", { method: "GET" }, token);
  }

  getMatterMemory(token: string, matterId: UuidString): Promise<MatterMemoryRecord> {
    return this.request<MatterMemoryRecord>(
      `/api/matters/${matterId}/memory`,
      { method: "GET" },
      token
    );
  }

  saveMatterMemory(
    token: string,
    matterId: UuidString,
    memory: MatterMemoryRecord
  ): Promise<MatterMemoryRecord> {
    return this.request<MatterMemoryRecord>(
      `/api/matters/${matterId}/memory`,
      { method: "POST", body: JSON.stringify(memory) },
      token
    );
  }

  listWorkflows(token: string, query?: ListWorkflowsQuery): Promise<WorkflowSummary[]> {
    return this.request<WorkflowSummary[]>(
      `/api/workflows${buildQuery({ category: query?.category, search: query?.search })}`,
      { method: "GET" },
      token
    );
  }

  listWorkflowCategories(token: string): Promise<WorkflowCategoryInfo[]> {
    return this.request<WorkflowCategoryInfo[]>("/api/workflows/categories", { method: "GET" }, token);
  }

  getWorkflow(token: string, workflowId: UuidString): Promise<WorkflowDetail> {
    return this.request<WorkflowDetail>(`/api/workflows/${workflowId}`, { method: "GET" }, token);
  }

  executeWorkflow(
    token: string,
    workflowId: UuidString,
    input: ExecuteWorkflowRequest
  ): Promise<ExecuteWorkflowResponse> {
    return this.request<ExecuteWorkflowResponse>(
      `/api/workflows/${workflowId}/execute`,
      { method: "POST", body: JSON.stringify(input) },
      token
    );
  }
}

export const QM_PACGATE_MINIMUM_SURFACE = {
  auth: ["POST /api/auth/login", "GET /api/auth/me"],
  matters: [
    "POST /api/matters",
    "GET /api/matters",
    "GET /api/matters/:id/memory",
    "POST /api/matters/:id/memory",
  ],
  workflows: [
    "GET /api/workflows",
    "GET /api/workflows/categories",
    "GET /api/workflows/:id",
    "POST /api/workflows/:id/execute",
  ],
} as const;
