# 2026-12-31 — 席位组织登录租户级路由与坐席积分记账修复

## 1. 现象

生产 `api.birdcoder.com`（网关镜像 `0.1.333`）上，已登录组织账号（`loginScope=ORGANIZATION`）
调用 `POST /anthropic/v1/messages`（`deepseek/deepseek-flash`）返回：

```json
{
  "type": "error",
  "error": {
    "type": "overloaded_error",
    "message": "upstream route is not available for model: deepseek/deepseek-flash (account group 'default-group' [id=597456926624831939] has no accounts bound for api='anthropic.messages' capability=Chat; 0 model routes and 7 account routes are loaded in catalog, but none are bound to this group with matching scope/capability); loginScope=ORGANIZATION"
  },
  "request_id": "433a7f64-3141-4bd2-bf82-5d8111246384"
}
```

同窗口 TENANT（个人）登录调用同一模型成功。日志：

- `route_selection_diagnostics`：`stage=no_group_bindings`，`api_key_id=0`，
  `tenant_id=100001`，`organization_id=2904049576270590581`，
  `account_group_id=597456926624831939`，`account_group_code=default-group`，
  `catalog_key/requested_model=deepseek/deepseek-flash`。
- 网关 `dependency_error` 把 Cloud Router 的 503 映射为 Anthropic `overloaded_error`；
  本次已保留真实 `reason`（上一轮 `0.1.291` 的通用 50301 覆盖已修复）。

## 2. 根因

### 2.1 组织登录仍优先选择组织自有分组，没有走租户统一池

`IDENTITY` 为 ORGANIZATION 登录时，`authenticated_context_from_auth_token_identity_with_routing`
先按组织作用域选择账号分组，仅在组织没有任何可用选择时才回落 tenant-unified
（`organization_id = 0`）。

生产库事实：

| 范围 | 分组 | 成员账号 | 带有效凭据的账号 |
| --- | --- | --- | --- |
| 组织 `2904049576270590581` | `default-group` id `597456926624831939`（`is_default=true`, `mixed`） | 37 | **0** |
| 租户 `100001` / `organization_id=0` | `default-group` id `1150079326059387300`（`is_default=true`, `mixed`） | 34 | 5（7 条有效 credential 路由） |

- 组织登录选中了组织自己的 `default-group`（存在且有 `is_default`），因此没有触发
  tenant-unified 回落；但该组 37 个账号都没有有效凭据，路由目录里实际只加载了
  5 个租户全局账号的 7 条 credential account route，于是选路阶段报
  `has no accounts bound ... 0 model routes and 7 account routes are loaded in catalog`。
- 个人 TENANT 登录解析为 `organization_id = 0`，直接选中租户 `default-group`
  `1150079326059387300`，所以可以正常调用。
- 根因不是账号组为空，而是**席位已分配的组织登录本应走租户统一池，不应使用组织自有账号路由**；
  组织自有账号仅服务 `ok-` 组织 API key。

### 2.2 坐席积分入账/扣减被 `acct_billing_history` 投影 SQL 阻断

生产 `membership_team_credit_posting`：

| posting | 金额 | 状态 | 说明 |
| --- | --- | --- | --- |
| `monthly_base`（2026-12-22） | 6000 | posted | 3 席 × 2000 |
| `expansion`（2026-12-23） | 1810 | posted | 增席补发 |
| `expansion`（2026-12-30） | 4029 | **failed**，重试 13 次 | `failed to insert billing history projection: column "amount" is of type bigint but expression is of type text at line 588` |

`sdkwork-account` 在 `99b39f1` 引入 `owner_type` 绑定后，位置参数整体后移，但
`acct_billing_history` INSERT 的 `::bigint` 转换仍停留在旧位置
（`$10::bigint`/`$12::bigint`），导致 `asset_code`/`amount`/`currency_code`/`points_delta`
的绑定与类型错位。结果所有经 `append_ledger_entry` 的 billing history 投影都会失败：

- 失败的 4029 增席积分无法入账；
- 扣减 Token Bank 钱包/坐席积分时写入账本历史也会失败。

`acct_token_bank_lot` 当前（修复部署前）：`granted=7810`、`remaining=7810`、
`reserved=0`，`expires_at=2027-01-20`；对应组织钱包 `acct_account`
`393594889389998080` `available_amount=7810`。修复后下一次重试应补记 4029，
可用余额变为 11839（如果期间没有消耗）。

旁证：生产日志 `2026-12-30T16:40:41Z` 的 `membership team-credit issuance sweep`
输出 `claimed=1 posted=0 failed=1`；同一 24 小时窗口 `ai_metering_usage` 有 3255 行，
但 `acct_billing_history` 新增 0 行，说明该投影失败影响所有账本历史写入，
不只影响团队积分入账，也会阻断模型调用的 Token Bank 扣减记账。

## 3. 生产坐席与积分核对

组织 `SDKWORK智能云`（`iamorg-500e6f87-aca2-4731-b4e3-087f9ecb0249` /
`2904049576270590581`）：

- 团队订阅 `392902827753664512`：`plan-team-starter`，`active`，
  `2026-12-20` 至 `2027-12-20`（grace `2027-12-27`），`seats_purchased=7`，
  `seats_used=3`，`strict`，`auto_assign_seat=1`，`organization_binding_status=bound`。
- IAM 有效成员 4 人：`4`（admin）、`389867608981110784`（owner）、
  `389867608637177856`（employee）、`388745419775021056`（employee），全部 active。
- 席位分配：

| seat_no | user | 成员 | 状态 | 备注 |
| --- | --- | --- | --- | --- |
| 1 | `389867608637177856` | test001@sdkwork.com | active | 可调用 |
| 2 | `388745419775021056` | admin001@sdkwork.com | revoked（2026-12-26） | 无有效席位，团队流量应 `403 team_seat_required` |
| 3 | `4` | Super Administrator | active | 可调用 |
| 4 | `389867608981110784` | admin0001@sdkwork.com | active | 可调用 |

- 组织 Token Bank 坐席积分池剩余 `7810`（base 6000 + expansion 1810；待补记 4029）；
  `membership_team_credit_cycle` `2026-12`：3 席 × 2000 = 6000；
  `membership_team_credit_schedule` active。
- 组织自有账号：37 行 active，但 `ai_upstream_account_credential` 有效凭据 0 条；
  因此组织自有 `ok-0-` key 目前没有可调用上游账号（运营未配置凭据），不影响席位登录走租户池。
- 组织 usage 当前 0 行（失败请求在路由前被拒绝，没有产生计费事实）。

## 4. 修复

### 4.1 `sdkwork-cloudrouter` — 席位组织登录固定租户统一路由

- `api/openai_auth_token.rs`：
  - ORGANIZATION auth-token 登录（含双 token 会话）**只**从验证租户的 unified
    `organization_id = 0` 分组池选组，不再考虑组织自有分组；`x-sdkwork-account-group`
    与用户模型路由规则也不能选到组织自有分组（规则仅在指向租户统一组时生效）。
  - `model_forbidden`/支持范围收窄改为按租户 unified 作用域判定，不再按组织自有账号范围判定。
  - 失败信息明确说明组织登录使用租户 unified 池、组织自有账号仅服务 `ok-` API key。
- `domain/account_group_routing.rs`：新增
  `select_session_account_group_for_tenant_unified_organization_login`（替换原
  org-first fallback 函数）。
- `domain/upstream_account_group_selection.rs`：`upstream_account_group_in_routing_scope`
  在 `allow_tenant_unified`（auth-token ORGANIZATION 登录）下只允许租户统一 `organization_id=0`
  分组，不再同时放行组织自有分组。
- `application/model_group_catalog.rs` / `api/openai_models.rs` / `api/openai_vendors.rs`：
  组织登录的模型分组列表/默认选中也只来自租户统一池。
- 计费/归因链路保持不变并验证：`organization_id` = 验证组织；
  `authorization_organization_id`/`billing_organization_id` = 验证组织；
  usage/request trace 记录 `membership_subscription_id`、`membership_seat_assignment_id`、
  `membership_seat_no`、`organization_member_id` 与路由到的租户统一分组快照；
  Token Bank 扣款使用 `billing_organization_id` 的组织钱包（`ORGANIZATION` owner，
  `owner_id=organization_id`），即扣除公司账户/坐席积分池。

### 4.2 `sdkwork-account` — 修复账本历史投影参数类型错位

- `store/billing_projection.rs`：修正 INSERT 占位符为
  `$10`（asset_code）、`$11::bigint`（amount）、`$12`（currency_code）、
  `$13::bigint`（points_delta），并加回归单测锁定列顺序与类型转换。
- 修复后 Team Credits 增席补记（4029）重试可成功，模型消费的 Token Bank
  扣减也可以正常写入组织账本历史与扣减坐席积分 lot。

### 4.3 标准规范与文档

- `sdkwork-specs/API_SPEC.md` §10.4.2.3 重写为
  “Seat-Based Organization Login Tenant-Unified Routing”：席位组织登录只走
  `organization_id=0` 池；组织自有分组仅 `ok-` API key 使用；计费/席位归因留在组织；
  Token Bank 扣组织钱包及坐席积分 lot。
- `sdkwork-specs/API_KEY_SPEC.md` §4：明确只有 `ok-` key 使用组织自有账号路由，
  非 `ok-` key 保持租户级；补充验证清单。
- `sdkwork-specs/BILLING_ACCOUNT_SPEC.md` §2/§7：同步组织登录路由与组织钱包/坐席积分扣减说明。
- `sdkwork-cloudrouter/specs/enterprise-subscription-invocation.md`、ADR
  `ADR-20261130-usage-seat-attribution.md` 2026-12-31 addendum、router-service README 同步。

## 5. 验证

- `sdkwork-account`: `cargo test -p sdkwork-account-repository-sqlx --lib billing_projection --no-fail-fast`
  — `1 passed; 0 failed`（账本历史投影列顺序/类型转换回归）。
- `sdkwork-cloudrouter` 定向单测（最新代码树）：
  - `--lib openai_auth_token` — `20 passed; 0 failed`（含组织登录固定租户池、
    不回落组织自有分组、header/用户规则不能选组织分组、无租户池 fail-closed）。
  - `--lib account_group_routing` — `10 passed; 0 failed`。
  - `--lib team_service_credit` — `27 passed; 0 failed`。
  - `--lib billing_subject_resolver` — `4 passed; 0 failed`。
  - `--lib upstream_account_group_selection` — `15 passed; 0 failed`。
- `sdkwork-cloudrouter` 全量 lib 回归：`1158 passed; 1 failed`；唯一失败为
  `infrastructure::sql::model_catalog_import::tests::decision_models_use_only_native_endpoints_with_the_declared_protocol`
  （`src/infrastructure/sql/model_catalog_import.rs:4473`，本次未改动该文件，
  与本次路由/计费改动无关，属既有失败）。
- 规范检查（网关仓库）：`check-api-operation-patterns.mjs` 通过、
  `check-api-response-envelope.mjs` 通过。
- `sdkwork-cloudrouter` SQL 租户隔离检查：`check-tenant-isolation-sql.mjs --root .` 通过。
- Rust 命名/清单检查：`check-rust-crate-naming-standard.mjs --root .` 0 error、
  `check-rust-manifest-standard.mjs --root .` 0 error。
- 未执行：cloudrouter edge-runtime 集成测试二进制编译（Windows 侧 AWS-LC/链接环境受限，
  见既有报告），以及真实生产部署后的端到端验证（待发布后核对）。

## 6. 发布与运维核对

- 需要重新构建并发布网关镜像（Cloud Router、account 均为网关内嵌依赖）。
- 部署后核对：
  1. 组织登录（有 active 席位用户）调用 `deepseek/deepseek-flash` 走租户
     `default-group` `1150079326059387300`，返回 200；
  2. `ai_metering_usage` / `ai_metering_request_trace` 出现
     `organization_id=2904049576270590581`、席位/订阅字段与租户分组快照；
  3. `acct_token_bank_lot`（坐席积分）`remaining_amount` 随消费下降，
     `acct_billing_history` 有对应组织扣减记录；
  4. `membership_team_credit_posting` 的失败 4029 行重试为 `posted`，
     坐席积分池补记为 11839（无消费情况下）。
- 无有效席位的成员（admin001 `388745419775021056`）继续按 `403 team_seat_required` fail-closed；
  如需让其调用，应由组织管理员重新分配 7 个已购席位中的空闲席位（当前 3/7 已用）。
