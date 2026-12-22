use super::sqlite::Store;
use rusqlite::{OptionalExtension, Result, params};

pub struct Pending {
    pub task: String,
    pub kind: String,
    pub key: String,
    pub query_only: bool,
}

impl Store {
    /// 仅在独占启动时调用。截止后撤回尚未派发的预留，不猜测在途结果。
    pub fn recover(&mut self, run: &str, now: i64) -> Result<Vec<Pending>> {
        self.before_write()?;
        let tx = self.db.transaction()?;
        let expired = tx.execute(
            "UPDATE runs SET state='expired', reserved=reserved-(SELECT coalesce(sum(reserved),0)
             FROM operations WHERE run_id=?1 AND state='prepared')
             WHERE id=?1 AND state='running' AND deadline_ms<=?2",
            params![run, now],
        )?;
        if expired == 1 {
            tx.execute(
                "UPDATE operations SET state='rejected' WHERE run_id=? AND state='prepared'",
                [run],
            )?;
        }
        tx.execute(
            "UPDATE operations SET state='unknown' WHERE run_id=? AND state='dispatched'",
            [run],
        )?;
        tx.commit()?;
        self.db
            .prepare(
                "SELECT task_id,kind,business_key,state='unknown' FROM operations
            WHERE run_id=? AND state IN ('prepared','unknown') ORDER BY rowid",
            )?
            .query_map([run], |r| {
                Ok(Pending {
                    task: r.get(0)?,
                    kind: r.get(1)?,
                    key: r.get(2)?,
                    query_only: r.get(3)?,
                })
            })?
            .collect()
    }

    /// 只有第一次持久化派发标记成功才可发送。
    pub fn claim(&mut self, run: &str, kind: &str, key: &str, now: i64) -> Result<bool> {
        self.before_write()?;
        Ok(self.db.execute(
            "UPDATE operations SET state='dispatched'
            WHERE run_id=?1 AND kind=?2 AND business_key=?3 AND state='prepared'
            AND EXISTS(SELECT 1 FROM runs WHERE id=?1 AND state='running' AND deadline_ms>?4)
            AND EXISTS(SELECT 1 FROM tasks WHERE run_id=?1 AND id=operations.task_id
                AND state NOT IN ('completed','cancelled','failed'))",
            params![run, kind, key, now],
        )? == 1)
    }

    /// Some 为平台确认的实际消耗；None 仅用于明确拒绝，未知不调用。
    pub fn resolve(
        &mut self,
        run: &str,
        kind: &str,
        key: &str,
        receipt: &str,
        cost: Option<i64>,
    ) -> Result<bool> {
        self.before_write()?;
        let tx = self.db.transaction()?;
        let state = if cost.is_some() {
            "confirmed"
        } else {
            "rejected"
        };
        let row = tx
            .query_row(
                "UPDATE operations SET state=?,receipt=? WHERE run_id=? AND kind=?
            AND business_key=? AND state IN ('dispatched','unknown') RETURNING reserved, task_id",
                [state, receipt, run, kind, key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((reserved, task)) = row else {
            return Ok(false);
        };
        let cost = cost.unwrap_or_default();
        if !(0..=reserved).contains(&cost) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.execute(
            "UPDATE runs SET reserved=reserved-?,spent=spent+? WHERE id=?",
            params![reserved, cost, run],
        )?;
        tx.execute(
            "UPDATE tasks SET revision=revision+1 WHERE run_id=? AND id=?",
            [run, &task],
        )?;
        tx.commit()?;
        Ok(true)
    }
}
