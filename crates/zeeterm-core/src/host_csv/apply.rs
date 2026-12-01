//! 落库：把主机 CSV 导入计划在单个事务里写入数据库，提交后只通知同步一次。

use std::collections::HashMap;

use crate::error::ZeetermError;
use crate::model::{
    AuthMethod, GroupDraft, HostDraft, IdentityDraft, IdentityKind, Protocol, ProtocolSettings,
};
use crate::ssh_config::{JumpTarget, PlanAuth};
use crate::store::db::Database;

use super::plan::{CsvImportPlan, CsvRow, PasswordCredentialName};

/// 导入完成后的统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsvImportOutcome {
    pub hosts_created: usize,
    pub groups_created: usize,
    pub identities_created: usize,
}

impl Database {
    /// 按 [`plan`](CsvImportPlan) 批量创建分组、密码凭据、私钥凭据和主机。
    ///
    /// - 全部在同一个事务里：任何一步失败（数据库错误、分组不存在、字段不合法）都整体回滚，不通知同步；
    /// - 全部成功后提交事务，同步只被通知一次；
    /// - 没写 `Group` 的行放进 `fallback_group_id`；写了 `Group` 路径的行按路径复用已有同级分组或新建。
    pub fn import_csv_hosts(
        &self,
        rows: &[CsvRow],
        plan: &CsvImportPlan,
        fallback_group_id: Option<i64>,
    ) -> Result<CsvImportOutcome, ZeetermError> {
        if plan.order.is_empty() {
            return Ok(CsvImportOutcome {
                hosts_created: 0,
                groups_created: 0,
                identities_created: 0,
            });
        }

        self.with_conn_write(|conn| {
            if let Some(group_id) = fallback_group_id {
                crate::store::groups::ensure_group_exists(conn, group_id)?;
            }

            // 1. 读出现有分组，按 (parent_id, name) 建立查找表（同一父分组下同名复用）。
            let mut group_map: HashMap<(Option<i64>, String), i64> = HashMap::new();
            {
                let mut stmt =
                    conn.prepare("SELECT id, name, parent_id FROM groups ORDER BY sort, id")?;
                let existing = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })?;
                for item in existing {
                    let (id, name, parent_id) = item?;
                    group_map.entry((parent_id, name)).or_insert(id);
                }
            }
            let mut groups_created = 0usize;

            // 2. 新建私钥文件凭据（只记路径，可选带口令；绝不读私钥文件）。
            let mut new_key_ids: Vec<i64> = Vec::with_capacity(plan.key_identities.len());
            let mut identities_created = 0usize;
            for item in &plan.key_identities {
                let draft = IdentityDraft {
                    id: None,
                    name: item.name.clone(),
                    kind: IdentityKind::KeyFile,
                    key_path: Some(item.path.clone()),
                    // KeyFile 的口令存在 secret 字段（见 store/identities.rs 与 resolve_auth）。
                    secret: item.passphrase.as_non_empty().map(ToOwned::to_owned),
                    passphrase: None,
                };
                let saved = Self::identity_save_in(conn, &draft)?;
                new_key_ids.push(saved.id);
                identities_created += 1;
            }

            // 3. 按拓扑顺序创建主机（跳板机在依赖它的主机之前），按需建分组与密码凭据。
            let mut created_host_ids: HashMap<usize, i64> = HashMap::new();
            for &index in &plan.order {
                let (Some(row), Some(row_plan)) = (rows.get(index), plan.rows.get(index)) else {
                    continue;
                };

                // 分组：写了路径按路径逐级复用 / 新建；没写用 fallback_group_id。
                let group_id = if row.group_path.is_empty() {
                    fallback_group_id
                } else {
                    let mut parent: Option<i64> = None;
                    for segment in &row.group_path {
                        let key = (parent, segment.clone());
                        let id = if let Some(&existing_id) = group_map.get(&key) {
                            existing_id
                        } else {
                            let saved = Self::group_save_in(
                                conn,
                                &GroupDraft {
                                    id: None,
                                    name: segment.clone(),
                                    parent_id: parent,
                                    sort: 0,
                                },
                            )?;
                            group_map.insert(key, saved.id);
                            groups_created += 1;
                            saved.id
                        };
                        parent = Some(id);
                    }
                    parent
                };

                // 凭据：密码认证有密码就按「<主机名> 的密码」新建密码凭据；私钥走 key_plan；agent 不绑凭据。
                let identity_id = match row.auth_method {
                    AuthMethod::Password => match row.password.as_non_empty() {
                        Some(secret) => {
                            let saved = Self::identity_save_in(
                                conn,
                                &IdentityDraft {
                                    id: None,
                                    name: PasswordCredentialName::for_host(&row.label),
                                    kind: IdentityKind::Password,
                                    key_path: None,
                                    secret: Some(secret.to_owned()),
                                    passphrase: None,
                                },
                            )?;
                            identities_created += 1;
                            Some(saved.id)
                        }
                        None => None,
                    },
                    AuthMethod::Key => match row_plan.auth {
                        PlanAuth::ExistingKey(id) => Some(id),
                        PlanAuth::NewKey(pos) => new_key_ids.get(pos).copied(),
                        PlanAuth::Password => None,
                    },
                    AuthMethod::Agent => None,
                };

                let jump_host_id = match row_plan.jump {
                    JumpTarget::None => None,
                    JumpTarget::Row(jump_index) => created_host_ids.get(&jump_index).copied(),
                    JumpTarget::Existing { id, .. } => Some(id),
                };

                let protocol_settings = match row.protocol {
                    Protocol::Ssh => None,
                    other => Some(ProtocolSettings::new(other)),
                };
                let draft = HostDraft {
                    id: None,
                    group_id,
                    name: row.label.clone(),
                    host: row.address.clone(),
                    port: row.port,
                    username: row.username.clone(),
                    auth_method: row.auth_method,
                    identity_id,
                    proxy_id: row_plan.proxy_id,
                    jump_host_id,
                    proxy_mode: row_plan.proxy_mode,
                    tags: row.tags.clone(),
                    sort: 0,
                    legacy_algorithms: row.protocol == Protocol::Ssh && row.legacy_algorithms,
                    protocol: protocol_settings.clone(),
                };
                let (saved, _) = Self::host_save_in(conn, &draft, protocol_settings.as_ref())?;
                created_host_ids.insert(index, saved.id);
            }

            Ok(CsvImportOutcome {
                hosts_created: created_host_ids.len(),
                groups_created,
                identities_created,
            })
        })
    }
}
