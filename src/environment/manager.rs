use super::lease::{Event, Lease};
use crate::storage::sqlite::Store;
use rusqlite::{OptionalExtension, Result, params};
use std::collections::BTreeSet;

pub struct Manager<'a> {
    store: &'a mut Store,
    run: &'a str,
    checked: bool,
}

impl<'a> Manager<'a> {
    pub fn new(store: &'a mut Store, run: &'a str) -> Self {
        Self {
            store,
            run,
            checked: false,
        }
    }

    pub(crate) fn new_reconciled(store: &'a mut Store, run: &'a str) -> Self {
        Self {
            store,
            run,
            checked: true,
        }
    }

    /// 仅在平台能确认所有在途操作的最终状态时传入完整占用集。
    pub fn reconcile(&mut self, live: Option<&BTreeSet<Lease>>) -> Result<bool> {
        self.checked = false;
        let Some(live) = live else { return Ok(false) };
        self.store.before_write()?;
        let tx = self.store.db.transaction()?;
        let local = tx
            .prepare("SELECT question,epoch FROM leases")?
            .query_map([], |r| {
                Ok(Lease {
                    question: r.get(0)?,
                    epoch: r.get(1)?,
                })
            })?
            .collect::<Result<BTreeSet<_>>>()?;
        if !live.is_subset(&local) {
            return Ok(false);
        }
        for l in local.difference(live) {
            tx.execute("DELETE FROM leases WHERE epoch=?", [l.epoch])?;
        }
        tx.execute(
            "UPDATE leases SET state='running' WHERE state<>'running'",
            [],
        )?;
        tx.commit()?;
        self.checked = true;
        Ok(true)
    }

    pub fn occupied(&self) -> Result<u32> {
        self.store
            .db
            .query_row("SELECT count(*) FROM leases", [], |r| r.get(0))
    }

    /// 用一条语句完成全局容量检查、占位和开启意图登记。
    pub fn reserve(&mut self, question: &str, now: i64) -> Result<Option<Lease>> {
        if !self.checked {
            return Ok(None);
        }
        self.store.before_write()?;
        self.store
            .db
            .query_row(
                "INSERT INTO leases(run_id,question) SELECT id,? FROM runs
             WHERE id=? AND state='running' AND deadline_ms>? AND (SELECT count(*) FROM leases)<3
             ON CONFLICT(question) DO NOTHING RETURNING epoch",
                params![question, self.run, now],
                |r| {
                    Ok(Lease {
                        question: question.into(),
                        epoch: r.get(0)?,
                    })
                },
            )
            .optional()
    }

    pub fn usable(&self, l: &Lease) -> Result<bool> {
        if !self.checked {
            return Ok(false);
        }
        self.store.db.query_row("SELECT EXISTS(SELECT 1 FROM leases WHERE run_id=? AND question=? AND epoch=? AND state='running')",params![self.run,l.question,l.epoch],|r|r.get(0))
    }

    pub fn event(&mut self, l: &Lease, event: Event) -> Result<bool> {
        self.store.before_write()?;
        let sql = match event {
            Event::Opened => {
                "UPDATE leases SET state='running' WHERE run_id=? AND question=? AND epoch=? AND state='starting'"
            }
            Event::Stop => {
                "UPDATE leases SET state='stopping' WHERE run_id=? AND question=? AND epoch=? AND state='running'"
            }
            Event::Timeout => {
                "UPDATE leases SET state='unknown' WHERE run_id=? AND question=? AND epoch=? AND state IN ('starting','stopping')"
            }
            Event::Closed => "DELETE FROM leases WHERE run_id=? AND question=? AND epoch=?",
        };
        Ok(self
            .store
            .db
            .execute(sql, params![self.run, l.question, l.epoch])?
            == 1)
    }
}
