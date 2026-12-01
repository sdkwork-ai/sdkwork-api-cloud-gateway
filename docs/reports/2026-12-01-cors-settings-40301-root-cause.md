# 生产事故复盘：`admin` 账号访问 CORS 跨域设置返回 `40301`（“requires a platform administrator”）

日期：2026-12-01
环境：`api.birdcoder.com` / `platform.birdcoder.com`，容器环境 `production`，镜像 `registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.171`
报障：登录的 `admin` 账号打开 `/admin/cors` 页面，`GET /backend/v3/api/system/cors/settings` 返回
`403 Permission required / code 40301 / "the platform CORS policy requires a platform administrator"`，
`traceId = 3d708cca-1231-4c61-9b72-4d6b724a8706`。

## 1. 结论（先看这里）

**前后端同时有问题，但主因在后端（平台网关）+ 部署链路，前端只有一处契约正确但依赖后端数据的兼容分支。**

| # | 问题 | 归属 | 是否直接导致本次 403 |
| --- | --- | --- | --- |
| 1 | 网关 `cors_admin::authorize` 用“租户字符串相等 + 单一 admin/owner 查询”判权，与平台管理员实际登录方式不匹配 | 后端（`sdkwork-api-cloud-gateway`） | 是 |
| 2 | 控制台入口签名 Access-Token（credential-entry bootstrap token）**自 2026-11-17 起过期**，签发服务自 2026-11-30 起每 20 分钟失败一次 | 部署/运维（`sdkwork-cloudrouter` 发行版 `cloudrouterctl` 旧版二进制） | 是（认证链） |
| 3 | 云路由控制台 `CorsSettingsPanel` 的 layered/flat 兼容分支“默认为 layered、无回退”，而后端只实现了 flat | 前端（`sdkwork-cloudrouter-pc-admin-site`） | 否（但一旦鉴权通过，保存会打不到正确契约） |

403 响应里的 `operationId: system.cors.settings.retrieve` **一定是平台网关自己**的
`cors_admin.rs` 发出的：云路由 `admin_cors_settings.rs` 的 `DomainError` 不会渲染
`operationId`/`i18nKey`，也不使用 `WebRequestContext`。所以这条 403 与云路由 layered 实现无关。

## 2. 证据链

### 2.1 网关侧日志

```
2026-12-01T06:02:50.076Z  INFO sdkwork_gateway_request{method=GET path=/backend/v3/api/system/cors/settings
  request_id=49b4ae58-… trace_id="339846cb-…"}:
  sdkwork_web_core::interceptors: web request accepted
  request_id=Some("3d708cca-1231-4c61-9b72-4d6b724a8706")
  api_surface=BackendApi operation_id=Some("system.cors.settings.retrieve") public_path=false
```

- 请求**被受理**（认证上下文解析成功），之后**没有任何后端错误日志**：既没有
  `platform CORS settings authorization lookup failed`（DB 异常分支），也没有 5xx。
  说明走的是 `authorize()` 里“查询正常返回 false”的分支 —— 即
  `caller_may_manage_platform_policy(tenant, scope_tenant, false)` 判定拒绝。
- 请求头含 `referer: https://platform.birdcoder.com/admin/cors`、`cookie`、`access-token`、
  `authorization`，`sec-fetch-site: same-origin`（经 `api.sdkwork.com` 根前缀转发到 `api.birdcoder.com`）。
- 同期启动日志：`applied admin-managed CORS policy version=0 dynamic_origins=0 tenant_id=0 environment=prod`
  —— `framework_cors_policy` 行是空的，`cors.dynamic.tenantId = 0`。

### 2.2 生产库实况（只读查询）

```
iam_organization_membership:
  100001 | org 0 | user_id 1 | owner | active      ← admin@sdkwork.com，租户 100001 的 owner
  其余 18 条均为 member|active
iam_application_installation（租户 100001）：
  tapp_100001_0_sdkwork_cloudrouter   app_id=sdkwork-cloudrouter   enabled
```

登录用户 `admin`（`admin@sdkwork.com`）确实是**租户 100001 的 owner**，其租户级登录
`organization_id = 0`。而策略行按 `cors.dynamic.tenantId = 0` 存储，调用方租户是 `100001`
—— 两者**永远不相等**，于是只能依赖 IAM 查询分支；而该分支只要有一个前提不满足（令牌过期、
组织域不一致、系统主体 `user_id=system` 无成员行），就返回 403。

### 2.3 认证链断裂（第二个独立故障）

平台控制台的登录入口（credential-entry bootstrap）要求携带一段 IAM 签发的
Access-Token，浏览器通过边缘注入的 `/__sdkwork/credential-entry-bootstrap.js` 获取
（trusted host channel），签发者是 systemd 单元 `sdkwork-cloudrouter-bootstrap-token.service`。

```
$ curl https://platform.birdcoder.com/__sdkwork/credential-entry-bootstrap.js   # 解 payload
{"iss":"sdkwork-iam-local","aud":"sdkwork-cloudrouter","tenant_id":"100001","organization_id":"0",
 "login_scope":"TENANT","user_id":"system","iat":1794934936,"exp":1794938536}
# iat = 2026-11-17T17:02Z, exp = 2026-11-17T18:02Z  → 早已过期
```

systemd 日志（每 20 分钟一次，自 2026-11-30 10:06 UTC 起全部失败）：

```
10:06 load tenant application failed: … relation "iam_tenant_application" does not exist at line 1498
11:06 load tenant application failed: … column "template_id" does not exist at line 3854
…（一直持续到 14:13，当前仍失败）
```

原因：`/etc/sdkwork/cloudrouter/credential-entry-bootstrap/token` 签发于 **Nov 18 01:02**，
该单元用的 `/opt/deploy/sdkwork-cloudrouter/bin/cloudrouterctl` 是 Nov 1 构建的发行版二进制，
其中仍写着 IAM 迁移 0043 之前的表结构（`FROM iam_tenant_application` 且列 `template_id/
template_version`）。IAM 合表后该表已被 `iam_application_installation` 取代、`template_id` 已删，
于是签发端永远拿不到安装行 —— 新的（可用的）入口 token 再也发不出来。

实测验证（把“认证”与“授权”分开）：

| 请求 | 结果 |
| --- | --- |
| 无任何凭据 `GET /backend/v3/api/system/cors/settings` | `401 40101 missing-access-token`（认证阶段拦截） |
| 只带过期的活端口 token（`Access-Token`） | `401 40101 missing-auth-token`（令牌不可验证） |
| 带网页内嵌的静态公开 token（`kid=public-app-token`） | 同样在认证阶段被拒 |

也就是说：**401 与 403 是两个不同阶段**。用户看到的 403 出现时，认证确实成功了（用的是会话里的
pair），随后被 `authorize()` 的判权逻辑拒绝；而真正让用户“怎么登都不对”的底层原因是入口 token
链已断——页面拿不到合法入口身份，任何会话重建都会退化。

### 2.4 云路由 0.1.171 的实际能力

- 已内嵌 `sdkwork-cloudrouter`（启动日志 `embedded cloud router ingress bind published for
  in-process consumers`），但其 `GET/PATCH /backend/v3/api/system/cors/settings`（layered 文档）
  **没有被请求命中**：菜单请求的响应里没有 `service_id = sdkwork-cloudrouter-backend-api`。
  该镜像携带的云路由构建不含 `admin_cors_settings.rs`（本地 `209af4b7b` 之后的改动并未进入 0.1.171）。
- 所以当前唯一生效的是网关自带的 **flat 契约**：`{item:{allowAllOrigins, allowedOrigins,
  allowCredentials, version}}`。
- 前端 `CorsSettingsService.ts`（本地 `209af4b7b`）已经能为 flat 文档提供“扁平模式”，但它
  **只认 `mode: 'flat'`**：以 `effective/environment` 是否存在判断，而这个判断依赖先拿到 200
  的 flat 文档；一旦后端是 layered 就永远走 layered（这是正确的，但缺少“保存 404/400 → flat 兜底”）。

## 3. 根因

1. **授权定义错位（主因）**：`cors_admin.rs` 把“平台管理员”实现成“调用方租户 == 存储租户，或
   `(tenant, organization_scope, user)` 的 admin/owner 精确匹配”。平台管理员以
   *租户级*（org `0`）登录，token 里出现 `organization_id = "0"`（系统主体甚至是
   `user_id = "system"` 且无成员行）、入口 token 过期后组织域会退化 —— 任一条件不成立即 403，
   没有第二个权威可用。文件头注释甚至记录了这张单分支判权已经“修过一次”，但仍只有一个 OR 分支。
2. **入口 Access-Token 断链**：旧版 `cloudrouterctl` 查询已删除的
   `iam_tenant_application.{template_id,template_version}`，签发服务 100% 失败，边缘注入的
   `credential-entry-bootstrap.js` 停留在 2026-11-17，控制台入口身份失效。
3. **契约不一致（前端）**：控制台 CORS 面板的 layered/flat 二选一没有“保存失败后回退 flat”的
   兜底，与“后端只实现 flat”的现状不匹配。

## 4. 修复（fix-forward，只增不减）

### 4.1 后端：单一平台管理员定义

新增 `crates/sdkwork-api-cloud-gateway/src/platform_authority.rs`：

- `trait PlatformAuthority`：`Arc<dyn PlatformAuthority>` 注入 `cors_admin`，判权逻辑不再散落在路由里。
- `IamPlatformAuthority`：按“任一成立”判权，且从最便宜到最贵：
  1. 调用方租户 == 配置的存储租户（`cors.dynamic.tenantId`；平台部署即平台租户，同时覆盖
     `user_id=system` 的入口令牌）；
  2. 调用方是自己租户的 active `owner`（`iam_organization_membership`）—— 安装的 bootstrap
     管理员正是这样登录的；
  3. 令牌所选组织域（含 `0` 哨兵）的 active `admin`/`owner`，配置了超级管理员账号时额外限定
     该账号；
  4. IAM 自带的权限解析器给出的 `iam:platform:admin` 引导操作员授权。
- 全部绑定**已验证的** tenant/user/organization（来自 `WebRequestPrincipal`），不读任何请求头；
  无 principal 一律 false；数据库异常仍返回 `50301`（fail-closed，不会放宽）。
- `cors_admin.rs` 改为委托 `state.authority.is_platform_admin(ctx)`，并保留
  `caller_may_manage_platform_policy` 纯函数；新增 `cors_admin_router_with_authority` 以便测试注入。

### 4.2 依赖与清单

- `Cargo.toml` 与 `crates/sdkwork-api-cloud-gateway/Cargo.toml` 增加
  `sdkwork-iam-bootstrap`（`foundation-appbase` feature 下启用），用于第 4 分支的权威权限解析，
  不复制 IAM 的 RBAC 语义。

### 4.3 部署侧（需运维执行，见第 5 节）

用新版本 `cloudrouterctl` 重新部署签发单元（安装表已改名），恢复 20 分钟一次的入口 token 轮换。

### 4.4 前端（`sdkwork-cloudrouter`，已具备，无需改动即不影响本次问题）

`209af4b7b` 已提供 flat 兼容；建议后续补“保存返回 400/404 时切换到 flat”的兜底，使 0.1.172
之后的混合部署也能稳定落盘（本次不改前端代码，避免越权修改依赖仓）。

## 5. 验证

| 检查 | 结果 |
| --- | --- |
| `cargo fmt -- --check` | 通过 |
| `cargo check -p sdkwork-api-cloud-gateway --all-targets` | 通过 |
| `cargo test -p sdkwork-api-cloud-gateway --lib platform_authority` | 6/6 通过 |
| `cargo test -p sdkwork-api-cloud-gateway --lib cors_admin` | 10/10 通过 |
| 全量 `--lib` | 91 通过，4 失败；4 个失败与本次改动无关（`PermissionDenied` 访问临时目录，已在基线 `2b41e72` 上复现） |
| 生产库只读核对 | `iam_organization_membership` 中 admin 为租户 100001 的 owner/active |

生产待执行（需要发布 0.1.172 并重建签发单元）：

```bash
bin/docker-image.sh build --image-tag 0.1.172          # 先在 agent.app.config.json 提升 currentVersion
bin/docker-deploy.sh install --environment production --yes
bin/docker-deploy.sh status --environment production
# 签发单元改用新发行版后：
systemctl start sdkwork-cloudrouter-bootstrap-token.service && systemctl status sdkwork-cloudrouter-bootstrap-token.service
curl -s https://platform.birdcoder.com/__sdkwork/credential-entry-bootstrap.js | head -c 80
```

## 6. 经验

1. “谁有权限”只能有一个权威实现：每个 surface 各写一份 SQL，就会像本次一样在“系统主体 /
   租户级登录 / 过期入口 token”三种合法形态上各漏一次。
2. 授权失败必须能定位到分支：本次 403 是静默返回，日志里既无拒绝原因也无实际 principal，
   排查只能靠反推。后续应把“拒绝分支 + principal 摘要”写进审计。
3. 发行版二进制与其查询的数据库 schema 是一个整体：`cloudrouterctl` 冻结在 Nov 1，库在 Nov 30
   合表，签发失败被 timer 吞了 20 分钟一轮的日志，前端只表现为“登录状态总是失效”。
4. 前端兼容分支要自带回退：二选一的契约探测不能只靠“先拿到 200 再判断”。
