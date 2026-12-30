# 2026-12-30 — 组织成员 403 `billing_subject_membership_required` 根因与修复

## 1. 现象

生产 `api.birdcoder.com`（镜像 `0.1.330`）上，组织登录成员调用模型接口
（`POST /anthropic/v1/messages`、`POST /v1/chat/completions`、
`GET /v1/models/.../groups`）返回 `403`，客户端错误信息为：

```json
{
  "error": {
    "message": "api key is bound to organization 2904049576270590581 but the user is no longer an active member; billing subject resolution failed",
    "type": "invalid_request_error",
    "code": "billing_subject_membership_required"
  }
}
```

日志窗口内 `2026-12-30T09:09Z–10:00Z` 的 403 请求来自浏览器双 token
（`authorization` + `access-token`）的 `deepseek-harness` 调用，访问日志只记录
`route_target=dependency service_id=sdkwork-cloudrouter-open-api status=403`。

## 2. 数据库与日志核对

| 核对项 | 生产证据 |
| --- | --- |
| IAM 成员关系 `iam_organization_membership` | 组织 `iamorg-500e6f87-aca2-4731-b4e3-087f9ecb0249`（名称 `SDKWORK智能云`，`status=active`）有 4 条有效成员：`4`（admin）、`389867608981110784`（owner）、`388745419775021056`、`389867608637177856`（employee），全部 `status=active`、`is_deleted=0` |
| 组织数值 scope | `sdkwork_utils_rust::organization_scope_id("iamorg-500e6f87-aca2-4731-b4e3-087f9ecb0249") = 2904049576270590581`，与报错组织编号完全一致 |
| 商业团队席位 | `membership_subscription` 有该组织 active/bound 的团队订阅，`membership_seat_assignment` 有 4 个有效席位 |
| 网关成员投影 `iam_gateway_membership` | **0 行**（生产全表为空） |
| 代码生产者 | 整个 `sdkwork-space` 没有任何代码写入 `iam_gateway_membership`；只有 CloudRouter 的计费主体解析与团队席位准入读取它 |

根因：`PostgresBillingSubjectResolver` 和 `PostgresTeamSeatAdmissionResolver`
只读 `iam_gateway_membership`（设计文档称由 IAM 同步/运维工具维护的投影），但该
投影的生产者从未实现，生产表一直为空。因此即使 IAM 成员关系、团队订阅和席位都
有效，所有组织作用域请求仍被解析为 `MembershipRequired` 并返回 403。旧实现还使
`CachedBillingSubjectResolver` 将该确定性 403 缓存 60 秒。

## 3. 修复

在 `sdkwork-cloudrouter` 中改为直接读取共享工作区 schema 的权威
`iam_organization_membership`（与 CloudRouter 现有认证令牌、管理端、安装器等
读取方式一致），不再依赖无生产者的 `iam_gateway_membership` 投影：

- 新增 `infrastructure/sql/postgres/organization_membership.rs`：按租户和用户读取
  `status = 'active'` 且 `COALESCE(is_deleted, 0) = 0` 的组织成员，联接
  `iam_organization` 获取名称快照，并在 Rust 侧用规范 `organization_scope_id`
  将原始 IAM 组织 id（`iamorg-<uuid>` 或数值 snowflake）投影为正数值 scope。
- `billing_subject_resolver.rs` 使用该权威读取，并把启动就绪检查指向
  `iam_organization_membership`；不再把无生产者的旧投影作为回退，避免已移除成员
  因陈旧投影行继续通过。
- `team_seat_admission.rs` 的成员有效性检查同样改为权威 IAM 成员读取。
- 无需数据回填或迁移：部署后现有 4 名有效组织成员立即解析为团队计费并进入既有
  订阅/席位准入；成员被移除后仍按 fail-closed 返回 403。

## 4. 回归验证

- 单元测试：`organization_membership` 2 passed、`team_seat_admission` 14 passed、
  `billing_subject_resolver` 4 passed。
- 实时 PostgreSQL e2e（`seat_cross_service_live_e2e`）：
  - 存在有效原始 IAM 成员关系、`iam_gateway_membership` 为 0 行时，解析为组织
    计费主体并带出名称快照；
  - IAM 成员 `status='left'` 即使存在陈旧 `iam_gateway_membership` active 行仍
    返回 `MembershipRequired`；
  - 字符串平面组织的席位准入在无投影行时仍正确准入，另一组织 scope 不会被误用。
- `check-tenant-isolation-sql.mjs --root .` 通过；
  `check-rust-crate-naming-standard.mjs --root .` 0 error。

## 5. 技术债清理与发布说明

修复位于 `sdkwork-cloudrouter`（详见
`sdkwork-cloudrouter/docs/engineering/reviews/REVIEW-20261230-iam-membership-billing-subject-authority.md`），
需要重新构建并发布网关镜像后生效；生产当前 `0.1.330` 与旧表中空投影无需手工
修补数据。同时已完成同类历史技术债清理：

- migration `0087_retire_iam_gateway_membership` 删除从未被写入的
  `iam_gateway_membership` 投影表；baseline、schema registry、契约、生成 schema
  和 OpenAPI components 不再物化该表；
- 清除代码/测试/文档中旧的投影引用、phantom 表名 `iam_gateway_billing_subject`
  以及未使用的 `SingleMembership` / `PrimaryMembership` 来源枚举；
- 回归核对剩余 `iam_gateway_*` 表（access policy / api key / account group /
  chain policy / risk rule）均有实际读写路径，无其他空壳投影表；
- 全量 schema 回归又发现 6 张仅存在于设计稿、从未被运行时代码读写的
  data-center 表（`dc_workspace`、`dc_data_source_credential`、
  `dc_data_source_test_log`、`dc_table_column`、`dc_dataset`、
  `dc_dataset_field`），已由 migration `0088_retire_unused_data_center_tables`
  删除并同步清理 registry、baseline、OpenAPI/SDK 元数据与前端契约中的
  `dc_data_source_test_log` 失效读取声明；清理后 CloudRouter 自有 schema 中
  零运行时引用的表为 0；
- 更新 `PLAN-2026-0004-team-account-billing.md`、历史评审说明和全局
  `BILLING_ACCOUNT_SPEC.md` 的权威成员表描述；迁移 0087 为不可逆
  forward-fix，生产升级时随下一个镜像版本执行。
