# 2026-12-28 — 模型 open-api 错误链路与 ORGANIZATION 登录 503 根因

## 1. 现象

DeepSeek Harness 通过 Anthropic 兼容模型 open-api 调用：

```http
POST /anthropic/v1/messages
x-api-key: <登录凭据>
x-bili-plugin-model: deepseek/deepseek-flash
```

生产日志（`api.birdcoder.com`，镜像 `0.1.291`）显示：

- TENANT（用户个人）登录会话调用成功：`2026-12-27T20:12:42Z` 返回 `200`。
- ORGANIZATION 登录会话调用失败：`2026-12-27T20:06:12Z–20:06:56Z`、
  `20:11:38Z–20:11:54Z` 共 19 次 `POST /anthropic/v1/messages` 返回 `503`，
  每次约 24 ms，且 Cloud Router 没有产生任何路由/计费日志。
- 网关 access 日志：
  `route_target=dependency service_id=sdkwork-cloudrouter-open-api status=503`。
- 网关 dependency error 日志最终只剩通用 ProblemDetail：

```json
{
  "type": "https://docs.sdkwork.com/problems/50301",
  "title": "Service unavailable",
  "status": 503,
  "code": 50301,
  "detail": "A required dependency is temporarily unavailable",
  "operationId": "anthropicCreateMessage",
  "i18nKey": "errors.result.50301",
  "traceId": "041a954b-9989-42a0-a487-9a54221cbdaa"
}
```

- 网关 vendor 错误层再把该 ProblemDetail 转成 Anthropic 线格式，客户端看到：

```json
{
  "type": "error",
  "error": {
    "type": "overloaded_error",
    "message": "A required dependency is temporarily unavailable"
  }
}
```

真正的原因、错误码和可执行修复说明全部丢失。

## 2. 调用链定位

1. `vendor_open_api_auth::bridge_vendor_authorization` 将 `x-api-key` 保留为
   open-api 凭据；`GatewayApiKeyResolver` 未命中 `iam_gateway_api_key` 后交给
   IAM resolver 的登录 token 通道。
2. IAM 会话表中 ORGANIZATION 登录会话：
   `organization_id = iamorg-500e6f87-aca2-4731-b4e3-087f9ecb0249`，
   `login_scope = ORGANIZATION`；该会话在 `20:11:26–20:11:57` 有效，
   正好覆盖失败请求；TENANT 会话从 `20:12:27` 起生效并调用成功。
3. `sdkwork-cloudrouter-edge-runtime::iam_auth_token_authenticator` 通过
   `parse_iam_sql_organization_id` 将 legacy 字符串组织 id 映射为正整数
   `2904049576270590581`，随后进入
   `authenticated_context_from_auth_token_identity_with_routing`。
4. 生产库 `ai_upstream_account_group` 中该组织有 71 个组织级分组（其中
   `llm` 16 个，包括 `official.deepseek.llm.1x`），但没有任何一个是
   `is_default = true`，用户也没有模型→分组路由规则。按 `API_SPEC.md`
   §10.4/§10.4.2，ORGANIZATION 登录不能回退到 `organization_id = 0` 的租户级
   分组；Cloud Router 以 `503 organization_account_group_unavailable` 拒绝，
   并返回了明确的修复提示（把该组织的一个分组设为默认，或配置用户模型路由规则）。
5. 该 `503` 响应由 Cloud Router 标记为 gateway-generated error 并转换为
   Anthropic 线格式。但网关内嵌 Web Framework 的 `ResponseIdentity` 阶段只对
   `RouteAuth::Compatibility` 跳过 `normalize_problem_response`，对声明了外部协议
   前缀/路由的 `OpenApiFlexible` 请求仍执行了“非 ProblemDetail 的 4xx/5xx 全部
   改写为标准流程”，于是把 Cloud Router 的厂商响应覆盖成通用 `50301`。
6. 之后网关 `vendor_open_api_errors` 只看到一个 `50301` ProblemDetail，按状态码
   合成 `overloaded_error` 和通用 detail，导致客户端完全无法判断是组织路由未配置。

## 3. 规范依据与修复

| 规范 | 要求 | 修复 |
| --- | --- | --- |
| `API_SPEC.md` §4.5.2 / §15 | 声明 `x-sdkwork-wire-protocol: external` 的厂商兼容操作必须保留上游错误 wire（状态、错误 shape、字段、消息） | Web Framework `ResponseIdentity` 对声明外部协议前缀或 route 级 `external_wire_protocol` 的响应保留厂商错误 body，仅对已有 ProblemDetail 做相关性字段 enrich |
| `API_SPEC.md` §15.3 | SDKWork 自有路由错误使用数字 `code`、`traceId`、`failedStage`、`reason`；厂商兼容路由使用对应厂商错误码/类型 | Cloud Router `protocol_error` 与网关 `vendor_open_api_errors` 对齐行业标准状态→类型映射（Anthropic / OpenAI / Google） |
| `API_SPEC.md` §15.2 | 客户端可读的安全 detail/reason；不泄露内部地址与凭据 | 网关 ProblemDetail 若只剩通用 `A required dependency is temporarily unavailable`，厂商错误消息优先使用稳定 `reason`；Gateway API key lookup 失败补充稳定 reason 并记录诊断日志 |
| `LOG_SPEC.md` §6 | WARN/ERROR 记录携带稳定 `error.code`、`error.type`、`error.message` 与 traceId | `dependency_error_observer` 同时解析 ProblemDetail 与嵌套厂商 `error` 对象，输出结构化 `error_code`/`error_type`/`error_message`/`trace_id`，并保留 `error_envelope` 摘要 |
| `API_SPEC.md` §10.4.2 | ORGANIZATION 登录只使用本组织分组，租户级路由资源永不回退 | 保持 fail-closed；错误消息区分“没有该能力分组”与“有分组但未设默认/路由规则”，并给出可执行修复 |

## 4. 错误线与错误码回归矩阵

### 4.1 通道边界

- **SDKWork 自有 API**（`app-api` / `backend-api` / 自有 `open-api`）：
  始终 `application/problem+json` `ProblemDetail`，数字 `code` 必须符合
  `API_SPEC.md` §15.3，带 `traceId`、`instance`、`operationId`、`i18nKey`。
- **厂商兼容 open-api**（`/v1/*` OpenAI、`/anthropic/v1/*` Anthropic、
  `/v1beta/*` Google 等）：保留上游错误 wire，不再被改写为 `50301`。

### 4.2 厂商错误类型映射（网关与 Cloud Router 一致）

| HTTP | Anthropic `error.type` | OpenAI `error.type` | Google `error.status` |
| --- | --- | --- | --- |
| 400 / 422 | `invalid_request_error` | `invalid_request_error` | `INVALID_ARGUMENT` |
| 401 | `authentication_error` | `authentication_error` | `UNAUTHENTICATED` |
| 402 | `billing_error` | `insufficient_quota` | `FAILED_PRECONDITION` |
| 403 | `permission_error` | `permission_error` | `PERMISSION_DENIED` |
| 404 | `not_found_error` | `invalid_request_error` | `NOT_FOUND` |
| 408 / 504 | `timeout_error` | `invalid_request_error`（映射见下） | `DEADLINE_EXCEEDED` |
| 409 | `conflict_error` | `invalid_request_error` | `ABORTED` |
| 413 | `request_too_large` | `invalid_request_error` | `INVALID_ARGUMENT` |
| 429 | `rate_limit_error` | `rate_limit_error` | `RESOURCE_EXHAUSTED` |
| 500 | `api_error` | `server_error` | `INTERNAL` |
| 501 | `api_error` | `server_error` | `UNIMPLEMENTED` |
| 502 / 503 | `api_error` / `overloaded_error`（503） | `server_error` | `UNAVAILABLE` |
| 529 | `overloaded_error` | `server_error` | `UNKNOWN` |

### 4.3 `/anthropic/v1/messages` 关键失败返回

| 场景 | HTTP | 客户端可见错误 | 关键 message / 处理 |
| --- | --- | --- | --- |
| 缺少凭据 | 401 | `error.type=authentication_error` | 保留框架安全 detail；`x-request-id` 携带 traceId |
| 无效/过期/矛盾 token | 401 | `authentication_error` | 框架 `40101/40103` ProblemDetail 在网关层转成 Anthropic wire，消息可读 |
| ORGANIZATION 登录无默认分组 | 503 | `overloaded_error` | 保留 Cloud Router 的 `organization_account_group_unavailable` 可执行说明（不得泄露内部字段名） |
| 模型不在可达分组支持列表 | 403 | `permission_error` | 保留 `model_forbidden` 说明 |
| 限流 | 429 | `rate_limit_error` | 保留 `Retry-After`，`code=rate_limit_exceeded`（OpenAI） |
| Provider 4xx（上下文超限等） | 4xx | 厂商语义类型 | 保留 `x-sdkwork-route-reason` 的 provider 原文，恢复给客户端 message |
| Provider/网关 5xx | 502/503 | `api_error`/`overloaded_error` | 内部细节只记日志，客户端收到安全、可操作的摘要 |
| Gateway 认证依赖故障 | 503 | `overloaded_error` | 有 `reason` 时优先返回稳定 reason；网关日志记录内部异常 |

## 5. 验证

- `sdkwork-web-core`：
  `external_wire_route_preserves_vendor_error_body_through_response_identity`
  验证外部协议 vendor 错误字节级透传，同时非外部路由仍归一化为 `50301` ProblemDetail。
- `sdkwork-api-cloud-gateway`：
  `vendor_error_envelope_fields_reach_the_log_line`、`vendor_open_api_errors::tests`、
  `dependency_error_observer::tests` 验证结构化日志、reason 回退、厂商错误透传与类型映射。
- `sdkwork-cloudrouter`：
  `protocol_error::tests`、`openai_auth_token::tests`、
  `invocation_http::protocol_error_mapping_tests` 验证组织分组错误消息与
  Anthropic/OpenAI/Google 状态类型映射。
- 数据库只读核对：ORGANIZATION 登录会话生命周期、组织分组归属与 `is_default` 状态。

## 6. `upstream_accounts/initialize_defaults` 404 根因与修复

生产日志 `2026-12-27T20:25:55.701Z` 起 5 次
`POST /backend/v3/api/ai/upstream_accounts/initialize_defaults` 返回 `404`
（`service_id=sdkwork-cloudrouter-backend-api`）。数据库核对：

- 首次调用在同一秒创建了 `relay.birdcoder.*` 与 `relay.sdkwork.*` 共 10 个
  `1.0x` 分组（`2026-12-27 20:25:55.645Z`），随后请求返回 `404`，账号未创建；
- 当时该组织已有 48 个供应商（33 个 `official`、15 个 `relay`），但供应商初始化只
  创建供应商/协议定义，没有初始化 `api_key` 认证方式；默认账号创建在
  `validate_supplier_bindings` 中以 `active upstream supplier auth method` 返回
  `DomainError::not_found`，HTTP 映射为 `404`；
- 随后的重试因为分组已存在，跳过分组创建后仍在保存账号处返回同一个 `404`。

修复：

- `sdkwork-cloudrouter` `a41e2942c`：供应商初始化时为每个供应商确保存在默认
  `api_key` 认证方式；`98085c82f` 进一步恢复被禁用/软删除的默认认证方式，跳过禁用
  的供应商与分组，并在列出已有账号编码时包含已软删除记录，避免重复创建冲突。
- 路由层 `domain_error` 与默认账号保存补充结构化 `WARN`/`ERROR` 日志，记录
  `operation_id`、`account_code`、`supplier_code`、`group_count` 与底层错误，
  后续同类失败可直接在日志定位到具体实体。
- 生产数据库已核对：48 个供应商均具备 active `api_key` 认证方式，10 个 relay
  分组存在且为 active；`ai_upstream_account` 当前为 0 行，说明此前保存账号事务
  正确回滚，没有留下半成品账号。

## 7. 其余 4xx/5xx 复核

对当前可读窗口内网关 access 日志全部 `status >= 400` 事件复核后，仅剩 8 次
`404`，均为运营配置缺口而非网关/CloudRouter 故障：

| 路径 | 次数 | 服务 | 原因与处理 |
| --- | --- | --- | --- |
| `GET /app/v3/api/updates/config` | 4 | `sdkwork-deploy-app-api` | 桌面更新客户端查询更新目标；生产 `deploy_app_update_target` 当前 0 行，按设计返回 `404 no published update target`。需在 Deploy 管理端发布对应 product/platform/architecture 更新目标，或由桌面端将 `404` 作为“暂无更新”处理 |
| `GET /app/v3/api/downloads/config/sdkwork-birdcoder2-portal-pc` | 4 | `sdkwork-deploy-app-api` | 门户请求的 catalog key 为 `sdkwork-birdcoder2-portal-pc`，生产库仅有 `birdcoder-desktop`（`product_key=app.sdkwork.birdcoder`）。门户已降级到内置 `downloads.config.json`；需运营侧发布匹配 catalog key 或在门户 runtime/`downloadCatalogKey` 指向已发布目录 |

- 窗口内未再出现 `5xx`。
- 此前的 `401 /v1/chat/completions`（`pi/1.11.0`，`20:34–20:57Z` 共约 150 次）
  为客户端 `x-api-key` 鉴权失败，未命中活跃网关 API key；新版本在鉴权失败时记录
  稳定 `reason`（`gateway-api-key-lookup-failed` / `gateway-api-key-row-invalid`）
  并在网关侧保留厂商错误 wire，便于客户端直接看到认证原因。
- `skills/featured_shelves` 的 `400` 源于生产镜像早于 `sdkwork-skills` 静态路由
  提交 `52ec87a`，下一次发布即包含该修复。
