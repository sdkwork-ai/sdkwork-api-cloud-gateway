# 2026-12-28 — Docker 4xx/5xx 回归与错误码契约加固

## 1. 范围与证据来源

- 生产主机 `api.birdcoder.com`，容器：
  - `sdkwork-api-cloud-gateway-production-i1-gateway-1`（镜像
    `registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.291`）
  - `sdkwork-api-cloud-gateway-production-deps-postgres-1`
  - `sdkwork-api-cloud-gateway-production-deps-knowledgebase-rpc-1`
- 采集项：网关 `GatewayAccessLogEvent` 中全部 `status >= 400`、
  `dependency_error` 拒绝事件、`ERROR`/`WARN` 日志、PostgreSQL
  `ERROR`/`FATAL` 日志。
- 规范依据：`API_SPEC.md` §4.5.2、§15.1、§15.2、§15.3、`LOG_SPEC.md`、
  `WEB_FRAMEWORK_SPEC.md`、`OBSERVABILITY_SPEC.md`。

## 2. 生产 4xx/5xx 与错误日志台账

### 2.1 已确认并修复的应用缺陷

| 事件 | HTTP/错误码 | 根因 | 修复 |
| --- | --- | --- | --- |
| `GET /backend/v3/api/system/dashboard/admin/overview`（示例 trace `4d1fb9cd-a59f-4db5-a349-96349210e7f1`） | `500` / `50001` | `LOAD_RECENT_USAGE` 投影了不存在的 `ai_metering_request_trace` 列（`catalog_key`、`model`、`modality`、`request_count`）；表约 445k 行时错误直接触发 500 | 修正为实际列 `requested_model_catalog_key` 等，增加基于基线 DDL 的列存在性回归测试；处理函数记录底层 `error`，客户端只返回安全 `50001` ProblemDetail |
| `GET /backend/v3/api/system/analytics/admin/overview`（trace `39307379-3e44-4d19-8eb0-7a8cae5faed0`） | `500` / `50001` | 冷启动 30 天聚合使用逐行 lateral 查询 + JIT，触发 pool `statement_timeout=30s` | 改为物化 `trace_snapshot` CTE 并 `SET LOCAL jit = off`；按同一份查询做成上下文关联错误日志与安全 ProblemDetail |
| `POST /backend/v3/api/ai/upstream_accounts/initialize_defaults`（`20:25:55Z` 起 5 次） | `404` / `40401` | 供应商初始化未创建默认 `api_key` 认证方式，保存默认账号时 `validate_supplier_bindings` 返回 `active upstream supplier auth method` 的 `not_found` | 供应商初始化补齐/恢复默认 `api_key`；跳过禁用供应商/分组；账号编码查询包含软删除记录；`domain_error` 与默认账号保存补充结构化日志 |
| `POST /anthropic/v1/messages`（ORGANIZATION 登录 19 次） | `503` / 厂商 `overloaded_error` | Web Core 把已声明的外部协议错误体重写成通用 `50301`，丢失 Cloud Router 的 `organization_account_group_unavailable` 可操作说明 | Web Core 识别外部协议路由并保留厂商错误体；网关厂商错误层透传字节并补齐 Anthropic `request_id` 与状态映射；组织登录保持 fail-closed，不回退租户分组 |
| 网关内建错误响应（例如 `421 host_not_allowed`、`429 rate_limit_exceeded`、内嵌依赖失败） | 状态码保留 | 旧 helper 生成 `type=about:blank`、`title=<内部 slug>`、缺少 `i18nKey`/`reason`，且 500/502 detail 直接拼接底层 `{error}` | 统一走 `SdkWorkProblemDetail`：标准 `https://docs.sdkwork.com/problems/<code>`、平台 title、`i18nKey=errors.result.<code>`、`instance`、`traceId`，内部 slug 存入 `reason`，内部错误 detail 脱敏为 `An internal error occurred`；底层 error 写入结构化日志 |
| `GET /backend/v3/api/knowledge/provider_catalog`、`provider_default` | `403` | 调用方只有 `knowledge.spaces.read`；这两个运营配置接口要求 `knowledge.platform.manage`（最小权限策略，`permission.rs` 已测试拒绝通配符/低权限） | 非后端缺陷；前端/调用方仅在具备平台管理权限时请求该入口，或由平台管理员授权 |
| 管理端/应用端读取失败（dashboard、analytics、app dashboard、api keys、cache、monitor、service node、installation status 等） | `500` / `50001` | 多处内部错误直接拼接 `DomainError`/数据库 error 到 detail，且未记录底层错误，排障只能靠复现 | `command_error::system_error_response` 统一记录 `context` + `error` 并输出安全 ProblemDetail；各模块内部错误补日志；dashboard/analytics 使用 `WebRequestContext` 关联 trace/instance/operationId/locale，validation 也走上下文 helper；`sdkwork-utils-rust` 的 `legacy_wire_result_code` 新增数字平台码识别（`from_i32`），防止 `"40401"` 等平台码误落 `50001` |
| Web Framework Problem 归一化丢失平台码与 locale | 4xx/5xx | `sdkwork-web-core::problem::map_result_code` 只映射部分平台码，其余被改写成 `50001`；`ProblemCorrelation` 未携带 locale；路径租户/组织不匹配统一落 `40301` | `map_result_code` 统一走 `SdkWorkResultCode::from_i32`；ProblemDetail 富化透传 `locale`（CloudRouter 上下文 helper 同步携带）；`WebFrameworkError` 增加明确结果码覆盖并将路径租户/组织拒绝映射为 `40303`/`40304` |
| 每小时 `REFRESH MATERIALIZED VIEW CONCURRENTLY skill_catalog_card` 失败（`:15:35` lock timeout、`:15:39` lock timeout、`:15:43` statement timeout） | 后台任务 WARN | ① 进程内重复 bootstrap 启动 3 个刷新任务，互相抢同一物化视图锁；② 视图逐 skill lateral 扫描（25.5 万行）约 10s+，并发刷新超过 pool 30s/10s 限制 | 共享进程级 catalog cache 与单次 refresher 启动守卫；刷新获取 `pg_try_advisory_lock`（按 schema 分键）避免多进程竞争；专用连接临时放宽 `statement_timeout/lock_timeout` 并在返回前恢复；新增迁移 `0019` 与 baseline 用一次分组聚合替代逐行 lateral |
| 每小时 `model ranking refresh worker run failed`（`:24`/`:25` statement timeout） | 后台任务 WARN | `WITH model_scope` 与 `billable_usage` 的 planner 选择 nested loop，对每个模型重扫 usage append；7 天窗口未下推到 `billable_usage` 两个分支；JIT 放大耗时 | 将租户/组织及 7 天时间窗口下推到两分支；事务内 `SET LOCAL jit=off` + `SET LOCAL enable_nestloop=off`（读取后恢复 `on`）。生产只读 `EXPLAIN ANALYZE` 验证耗时约 1.1s（原 >120s timeout） |
| 每分钟 `inventory.sweep` 对 `demo-order-1` 告警 `reserved inventory stock is inconsistent` | 后台任务 WARN | `sdkwork-inventory` 的 demo seed 创建了 2 件 `demo-reservation-1` 预占，但 `demo-stock-160001` 的 `reserved_quantity=0`，导致过期释放 sweeper 每分钟失败且永远无法释放 | 修正 demo stock seed 同步扣减 available 并记 `reserved_quantity=2`（提交 `1d33f2d`），并新增升级迁移 `0003_demo_inventory_reservation_consistency`（提交 `5ffd6f3`）修复既有生产数据的 reserved_quantity；迁移生效后 sweeper 可正常释放预占并停止告警 |
| 网关 Problem `instance` 可能回显路径中的资源 ID | 4xx/5xx | `instance` 直接使用未脱敏请求路径 | 统一通过 `redact_http_path_segments` 脱敏后写入 `instance`，保留方法前缀与路由结构 |

### 2.2 经核对为运营配置/客户端行为，不属于网关或依赖代码缺陷

| 事件 | HTTP | 核对结论 | 后续动作 |
| --- | --- | --- | --- |
| `GET /app/v3/api/updates/config` | `404` | 请求来自桌面端更新器（`node` UA）；生产 `deploy_app_update_target` 表 0 行，按 `public_update_target_repo` 设计返回 `no published update target ...`。客户端 `source.ts` 对非 2xx 返回 `undefined` 并回退打包 feed，不影响启动 | 运营在 Deploy 管理端配置对应 product/platform/architecture 更新目标；无配置前客户端按“暂无更新”降级 |
| `GET /app/v3/api/downloads/config/sdkwork-birdcoder2-portal-pc` | `404` | 门户 runtime 默认 catalog key 为 `sdkwork-birdcoder2-portal-pc`，生产 `deploy_download_catalog` 仅有 `birdcoder-desktop`（`product_key=app.sdkwork.birdcoder`）。门户 `backendCatalog.ts` 捕获错误后回退内置 `downloads.config.json` | 运营发布匹配 catalog key，或把门户 `downloadCatalogKey`/runtime downloads pointer 指向 `birdcoder-desktop` |
| `GET /api/v1/routing/host` | `429` / `42901` | 内嵌路由服务的限流器按策略返回；`42901`、`failedStage=rate-limit`、`reason=rate-limit-exceeded` 符合 §15.3 | 观察为健康探针/爬虫触发；如为内部探针可调整限流白名单 |
| `GET /`、`GET /phpinfo` 非允许 Host | `421` / `40001` | 网关 Host allowlist 拦截；修复前响应缺标准字段，修复后为标准 `40001` ProblemDetail（`reason=host_not_allowed`），保留 421 状态 | 无（安全拦截正常） |
| `POST /v1/chat/completions` 旧窗口 `401`（约 150 次，UA `pi/1.11.0`） | `401` | 客户端携带的 `x-api-key` 未通过 IAM 网关 key 鉴权；不是服务端 5xx/路由错误。新版本补充 `gateway-api-key-lookup-failed`/`gateway-api-key-row-invalid` 稳定 reason 并保留厂商错误 wire | 使用有效/未吊销的 SDKWork API key；若为客户端错误 key 管理问题由客户端提示 |
| PostgreSQL 日志 `column "space_id" does not exist`、`operator does not exist: text ->> unknown`、`column p.lifecycle_status does not exist`、`relation ai_routing_change_log/deploy_update_target does not exist` | SQL ERROR | 均为每小时/手动诊断查询或只读核对查询（非应用 SQL）；应用侧 `column t.catalog_key` 已由 dashboard 修复 | 无（诊断命令不是应用路径） |

## 3. 错误码与返回体规范落地清单

- **SDKWork 自有 API**（`app-api`、`backend-api`、自有 `open-api`）：
  - HTTP 4xx/5xx 必须 `application/problem+json`；
  - 必填：`type`、`title`、`status`、`code`（数字）、`traceId`、`instance`；
  - `code` 来自 §15.3 平台注册表：`40001/40003/40004`、`40101–40104`、
    `40201`、`40301–40304`、`40401`、`40501`、`40801`、`40901`、`41201`、
    `41301`、`41501`、`42201`、`42301`、`42801`、`42901`、`50001`、`50201`、
    `50301`、`50401`；
  - `type=https://docs.sdkwork.com/problems/<code>`，`title` 使用平台
    `SdkWorkResultCode::title()`，`i18nKey` 默认 `errors.result.<code>`；
  - `operationId`、`instance`、`locale` 由 Web Framework 按匹配路由与请求上下文填充；
  - `reason` 携带稳定非敏感诊断原因（如 `host_not_allowed`、
    `dependency_surface_unavailable`、`rate_limit_exceeded`），不承载 SQL/堆栈/凭据；
  - 500/503 的客户端 `detail` 使用安全固定文案，底层原因只进入服务端日志；
  - 校验错误使用 `40001` 或 `40003`，字段级细节放 `errors[]`（`field`、`message`、
    可选 `code`/`i18nKey`/`params`）。
- **厂商兼容 open-api**（`/v1/*`、`/anthropic/v1/*`、`/google/v1beta/*`、
  `/v1beta/*`）：保留厂商 type/status/error shape，不再被改写为 SDKWork
  `50301`；Anthropic 错误体携带 `request_id`，并在 `x-request-id`/`request-id`
  头回传 traceId；OpenAI/Google 映射在网关和 Cloud Router 两端保持一致。
- **成功响应**：HTTP 2xx JSON 使用 `SdkWorkApiResponse` 且 `code=0`；dashboard /
  analytics / app dashboard 改为按请求上下文生成 `traceId` 与
  `x-sdkwork-trace-id`，避免响应 traceId 与请求不一致。

## 4. 回归验证结果

- 网关单元测试：`cargo test -p sdkwork-api-cloud-gateway --lib`
  **121 passed, 0 failed, 1 ignored**（`runtime::tests` 14 项通过）；覆盖标准
  ProblemDetail 字段、500 内部细节脱敏、instance 路径脱敏、421 `host_not_allowed`、
  vendor error 透传与 dependency observer 日志解析。
- 额外修复：`admin_service_registry` 的 `not_found` 响应曾传入未映射字面量 `"40401"`，
  会落入 `50001`；已改为映射到 `40401` 的 legacy code，并在 utils 增加数字平台码识别；
  usage logs 等内部读取失败也补齐日志与安全 detail。
- 网关 API 契约检查：`check-api-operation-patterns.mjs --workspace .` 与
  `check-api-response-envelope.mjs --workspace .` 均通过。
- Utils：`cargo test -p sdkwork-utils-rust --lib http_api::tests` **27 passed**；
  `legacy_wire_result_code` 新增数字平台码识别与 `from_i32` 回归覆盖。
- Web Framework：`problem::tests` **13 passed**、`path_resource_guard` **4 passed**、
  `web-axum correlation` **2 passed**；`cargo check -p sdkwork-routes-web-framework-backend-api` 通过。
- CloudRouter：`cargo check -p sdkwork-cloudrouter-router-service` 通过；
  `api::response::tests` **19 passed**；
  `check-api-operation-patterns.mjs` 与 `check-api-response-envelope.mjs` 通过；
  dashboard SQL 契约测试
  `recent_usage_projection_references_only_existing_trace_columns` 通过；
  model ranking SQL 契约测试（`postgres_model_ranking_refresh_store_sql_contract`）
  **10 passed, 0 failed**（含窗口下推、branch 过滤、planner 设置回归断言）。
- CloudRouter 生产只读 `EXPLAIN ANALYZE`（7 天窗口、platform scope）验证
  model ranking 聚合由 >120s 超时降至约 **1.1s**（`SET enable_nestloop=off`）。
- Skills：`cargo check -p sdkwork-intelligence-skills-repository-sqlx
  -p sdkwork-api-skills-assembly` 通过；
  `check-database-framework-standard.mjs --root .` 通过。
- Models：`cargo check -p sdkwork-models-catalog-repository-sqlx` 通过。
- 部署前还需按发布流程执行 `bin/docker-release.sh`（生产仍运行 `0.1.291`，
  上述修复进入下一次镜像发布后才会在 Docker 日志中生效；网关版本号已提升至
  `0.1.292`，发布前请确认工作树仅包含已提交改动）。

## 5. 规范治理待确认项（非本轮阻塞）

- `sdkwork-utils-rust::SdkWorkResultCode` 已包含 `40201`（INSUFFICIENT_BALANCE）、
  `41101`（PAYMENT_GATEWAY_REJECTED）、`60002`（QUOTA_EXCEEDED），但
  `sdkwork-specs/API_SPEC.md` §15.3 与 `templates/openapi/components/schemas/sdkwork-result-code.yaml`
  的公开枚举尚未同步登记；修改全局标准需人工评审，本轮保持运行时向后兼容并已在
  `from_i32` 中覆盖全部枚举值。
- 生产 `0.1.292` 发布后应再次检查 Docker 日志，确认：
  - dashboard/analytics 的 `50001` 消失；
  - skills 每小时 `:15` 的刷新告警消失且 row_count 更新；
  - model ranking 每小时刷新不再出现 statement timeout；
  - `updates/config`、`downloads/config` 的 404 是否已由运营配置消除（或保持可解释降级）

## 6. 0.1.293 生产复核与组织登录 503 修复

- 生产于 2026-12-28 06:10 UTC 升级到 `0.1.293`；已包含 `skills` 迁移 0019 与
  `models` 排名刷新修复，但尚未包含本轮新提交的 gateway、web-framework、
  cloudrouter、inventory 修复（这些提交在发布后推送）。
- `0.1.293` 观测到的新 5xx：
  - `POST /anthropic/v1/messages`、`GET /v1/models/.../groups` 返回 `503`：
    `organization_account_group_unavailable` / `overloaded_error`。根因是
    组织作用域的账号分组由 `upstreamAccounts.initializeDefaults` 创建，但该
    流程未创建组织默认混合组、未把组织账号加入默认组、未为组织供应商和分组
    写入 `ai_resource_binding`（生产组织 `2904049576270590581` 有 86 个分组、
    37 个账号，`is_default` 分组为 0，资源绑定为 0），导致组织登录按规范
    fail-closed。修复：
    - `default_account_initialization` 在作用域无默认分组时创建
      `default-group`（mixed、`is_default=true`），补齐账号成员关系，并按
      seed 模板幂等补齐供应商/官方分组/中转分组/默认分组的资源组授权；
    - 迁移 `0080_organization_default_account_group_backfill` 为既有组织作用域
      回填默认组、成员关系与资源绑定（仅在事务回滚演练中验证，未直接执行于
      生产）。
- 网关新增修复：
  - 已知路径方法不匹配返回标准 `405` / `40501` + `Allow` 头（提交 `df87180`）；
  - comments proxy 的 413/502 改为标准 ProblemDetail、脱敏 `instance`、记录上游
    错误并补齐 access log/metrics（提交 `2f14c06`）。
- Web Framework 新增修复：
  - 共享 deploy admission 缓存命中改为无锁读取，仅在 miss 时串行刷新并等待
    在途刷新（`sdkwork-web-framework` 提交 `6cc6e00`）；修复高并发管理请求下
    1s slot 超时导致的 `50301` / `failedStage=deploy-app-admission`；
  - PostgreSQL 部署变更监听器 30s 无通知是正常空闲，不再当作断线重连并清空
    本地/共享缓存（提交 `3b6063b`），消除每 30s `deploy invalidation listener
    disconnected` 告警和缓存抖动。
- 迁移 `0080` 回滚演练结果（生产只读事务内执行后 `ROLLBACK`）：默认组 1 个、
  成员 37 条、分组资源绑定 35+145 条、供应商资源绑定 57 条，组织账号全部加入
  默认组（仅 `sand_ai` 无对应平台资源组模板）。
- `0.1.293` 技能刷新已于 07:11 UTC 成功执行（14s，`row_count=254997`），无此前
  `skill_catalog_card` 超时告警；库存 sweeper 告警仍存在，待 inventory 0003
  随下一次发布生效。
- 对 `0.1.293` 新增 4xx 的线上响应契约抽检（`Application/problem+json`）：
  - `401 /app/v3/api/oauth/providers`、`/app/v3/api/system/iam/runtime`：
    `40101`、`operationId`、`i18nKey`、`authProfile=credential-entry-bootstrap`、
    `failedStage=request-context-resolution`、`reason=missing-bootstrap-access-token`，
    来自过期/缺失 bootstrap Access-Token，非代码缺陷；
  - `404 /app/v3/api/cashier/{token}`：`40401` + 安全 detail「cashier link is not payable」；
  - 未知路由：`40401` + `reason=route-not-in-manifest`；
  - 厂商兼容 `/v1/models/...` 保持 OpenAI `authentication_error` wire，不套 SDKWork
    envelope。
- 仍待后续发布验证：inventory 迁移 0003（每分钟 sweeper 告警）、cloudrouter
  0080 组织作用域修复、deploy admission `503` 与 30s 缓存清空告警消除。

## 7. 后续生产窗口新增 5xx 回归（07:45–10:35 UTC）

| 事件 | HTTP | 根因 | 修复 |
| --- | --- | --- | --- |
| `POST /app/v3/api/apps/{appId}/activate` 4 次 | `500` / `50001` | `set_app_status_repo` 先把 app id 解析为内部 `bigint` 后又绑定到 SQL 的 `uuid` varchar 列，报 `operator does not exist: character varying = bigint`；同时状态读取只按 `uuid` 匹配，传入数字内部 id 时会误报不存在 | `sdkwork-deployments` 提交 `9aaf47e`：统一先 `resolve_app_internal_id`，状态读取与更新均按内部 `id` 定位并保留 `RETURNING uuid` 用于缓存刷新 |
| `POST /backend/v3/api/iam/installations` 20 次 | `503` / `50301` | `provision_tenant_application` 的不可变绑定冲突、OAuth clientId 冲突、权限组/配置校验失败都被统一映射为无日志的 503，既无法排障也掩盖 4xx 语义 | `sdkwork-iam` 提交 `dcf1cde6`：冲突映射 409 `iam_installation_provision_conflict`，校验失败映射 400 `iam_installation_provision_invalid`，503 分支补 `tracing::error!` 包含底层 error |
| `POST /app/v3/api/auth/sessions` 39 次、group members 2 次 | `503` / `50301` | `failedStage=deploy-app-admission reason=deploy-app-status-unavailable`，为既有共享缓存并发锁与 30s 清缓存缺陷 | 已由 `sdkwork-web-framework` `6cc6e00`、`3b6063b` 修复，待发布 |
| `PATCH /app/v3/api/apps/{appId}` 8 次 | `409` / `40901` | 对 `ACTIVE` 应用修改 endpoint kind 的业务状态约束，返回标准 `40901` ProblemDetail | 非后端缺陷；客户端应仅对 `DRAFT` 应用提交该字段修正 |
| `POST /app/v3/api/apps/{appId}/activate` 4 次 | `400` / `40001` | 缺少 `Idempotency-Key`，`failedStage=idempotency`，符合命令幂等契约 | 非后端缺陷；客户端补幂等键后重试（随后触发上方 500 已修复） |
| `POST /backend/v3/api/iam/access_credentials` 1 次 | `404` | 目标 installation 不存在，返回标准 `40401` ProblemDetail | 非后端缺陷 |
| `POST /backend/v3/api/ai/upstream_accounts/{accountId}/verify` 1 次 | `404` / `40401` | 目标账号 `395824787831652352` 属于组织 `2904049576270590581`，请求主体作用域不匹配，按组织隔离返回 not-found | 非后端缺陷；运营需用目标组织登录作用域验证该组织账号 |
| 10:49–10:50 UTC 增量窗口 | — | 仅 1 次 `verify` 404；无新增 5xx，最新访问时间 10:50:35 UTC | 继续等待发布后复核既有 503/500 修复 |

## 8. 0.1.293 生产窗口 09:18–13:10 UTC 4xx/5xx 复核

采集对象：`sdkwork-api-cloud-gateway-production-i1-gateway-1`，镜像
`registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.293`，日志窗口
`2026-12-28T09:18:46Z`–`2026-12-28T13:09:58Z`（143,800 行）。

网关访问状态统计：`101: 1`、`200: 14000`、`201: 8`、`400: 4`、`404: 13`、
`422: 3`、`500: 16`、`503: 8`。日志级别：`ERROR 22`、`WARN 1440`。

| 事件 | HTTP | 根因与核对 | 修复/处置 |
| --- | --- | --- | --- |
| `POST /app/v3/api/knowledge/agent_profiles/{profileId}/bindings` 12 次（ORGANIZATION `2904049576270590581`） | `500` / `50001` | `kb_agent_knowledge_binding` 复合外键 `fk_kb_agent_binding_space_scope (tenant_id, organization_id, space_id)` 冲突。空间按请求 org `2904049576270590581` 创建；agent profile/binding 仍用部署 runtime org `1` 的固定 store 写入，FK 必然失败。同一缺陷也使 TENANT（org `0`）登录的 profile/binding 落到 org `1` 并导致跨 scope 不可见。 | 修复 `sdkwork-knowledgebase`：`PostgresKnowledgeAgentProfileStore`/`PostgresKnowledgeRetrievalProfileStore` 增加请求组织 lane（事务内 `set_config('app.current_organization_id', <lane>, true)`）；`HostedAgentService` 所有 profile/binding/preview/chat 操作按 `effective_organization_id` 构造 store；agent 检索的 space mode/RAG 校验按请求组织读取。详见 `sdkwork-knowledgebase/docs/engineering/reviews/REVIEW-20261228-knowledgebase-agent-profile-organization-lane.md`。 |
| `POST /app/v3/api/generations/pricing/estimate` 6 次 | `503` / `50301` | CloudRouter 估算器构造 `ResourceDefinition` 时未带 `account_group_id`；session 认证（无 API key 兜底）触发 `account group id is required when no API key backs the pricing session`。 | 修复 `sdkwork-cloudrouter`：按请求 modal 与 `(tenant_id, organization_id)` 精确选择 scope 内默认 session account group，并作为 pricing subject 传入；organization 登录不借用 tenant-global 分组，缺失时返回 `priced=false` 诊断而不是 503。 |
| `GET /v1/models` 2 次 | `503` | 组织作用域 `2904049576270590581` 有 86 个账号分组但 `is_default` 数量为 0、无 `default-group`（同租户 `organization_id=0` 有 1 个默认组/71 个分组），命中 `organization_account_group_unavailable`。 | 已由 `sdkwork-cloudrouter` 提交 `88f536f37`/`ebf834760` 补全组织初始化并增加迁移 `0080_organization_default_account_group_backfill`；发布时需执行该迁移回填既有组织默认组、成员关系与资源组授权。 |
| `POST /app/v3/api/apps/{appId}/activate` 4 次 | `500` / `50001` | Deploy `set deploy_app status` 将内部 `bigint` id 绑定到 `varchar` uuid 列，报 `operator does not exist: character varying = bigint`。 | 已由 `sdkwork-deployments` 提交 `9aaf47e` 修复（先解析内部 app id，再按内部 id 更新并 `RETURNING uuid`），待下一次发布。 |
| `POST /app/v3/api/apps/{appId}/activate` 4 次 | `400` / `40001` | 首次请求缺少 `Idempotency-Key`，`failedStage=idempotency`，符合命令幂等契约。 | 非后端缺陷；客户端补充幂等键后重试（后续 500 已按上项修复）。 |
| `GET /app/v3/api/knowledge/spaces/{id}` 6 次 | `404` / `40401` | 请求来自组织 `2904049576270590581` 会话，目标空间分别属于 `organization_id=0`（5 个，TENANT/legacy）和 `organization_id=1`（1 个，legacy）。按 API_SPEC §10.4，org 登录不得回退读取其他 lanes；`spaces.retrieve` 不在 §10.4.2 fallback 白名单。 | 非缺陷；保持组织隔离 fail-closed。客户端应清理跨 scope 持久化的旧 space id。 |
| `GET /backend/v3/api/ai/upstream_suppliers/{supplierId}/recharge/subscriptions/plans` 3 次 | `422` / `42201` | Supplier `393843428921712641`（`sdkwork-cn`，org `2904049576270590581`）唯一活跃账号 `395824788741816320` 活跃凭据数为 0，触发 `recharge_binding_missing`/连接配置校验（422）。 | 运营配置：为该供应商上游账号补充 relay recharge API key 凭据。非代码缺陷。 |
| `GET /app/v3/api/updates/config` 5 次、`GET /app/v3/api/downloads/config/sdkwork-birdcoder2-portal-pc` 1 次 | `404` | 生产 `deploy_app_update_target`/download catalog 未配置对应目标（已知运营配置项，客户端有内置降级）。 | 运营配置 update target / download catalog；非代码缺陷。 |
| `POST /backend/v3/api/ai/upstream_accounts/{id}/verify` 1 次 | `404` | 账号属于组织 `2904049576270590581`，调用主体 scope 不匹配，按组织隔离返回 not-found。 | 非缺陷；使用目标组织登录 scope 操作。 |
| `WARN deploy_app_cache invalidation listener disconnected`（每 30s） | — | `0.1.293` 包含旧 `sdkwork-web-framework`；`3b6063b` 已把 30s 空闲等待视为正常而非断线清缓存。 | 已修复待发布。 |
| `WARN inventory.sweep reserved inventory stock is inconsistent`（每分钟） | — | `sdkwork-inventory` demo 预占 seed/migration 不一致。 | 已由 `1d33f2d`/`5ffd6f3` 修复，待发布执行迁移 0003。 |

发布顺序建议：构建并部署下一版本网关镜像（含 `sdkwork-knowledgebase`、
`sdkwork-cloudrouter`、`sdkwork-deployments`、`sdkwork-web-framework`、
`sdkwork-inventory` 上述提交），部署前执行 cloudrouter 迁移 `0080` 与
inventory 迁移 `0003`，随后复核上述 500/503 与告警是否清零。。
