//! Exercise the actual standalone projection, fenced mutation and readback
//! against two independent, versioned, invented records.
use super::*;
use crate::review::managed::{
    self,
    tests::{fixture, owned, submit},
};
use std::cell::RefCell;

struct Calendar {
    rows: RefCell<Vec<Event>>,
    permit: Option<Rc<dyn Fn() -> Result<()>>>,
}
impl Writer for Calendar {
    fn guard(&mut self, g: Rc<dyn Fn() -> Result<()>>) {
        self.permit = Some(g);
    }
    fn lookup(&self, _: &str, key: &str, _: Option<&Receipt>) -> Result<Option<Event>> {
        Ok(self
            .rows
            .borrow()
            .iter()
            .find(|e| e.mirror_key.as_deref() == Some(key))
            .cloned())
    }
    fn redact(&self, _: &str, _: &str, _: &Receipt) -> Result<Option<Receipt>> {
        unreachable!()
    }
    fn write(&self, _: &str, _: &Mirror, _: Option<&Receipt>) -> Result<Receipt> {
        unreachable!()
    }
    fn delete(&self, _: &str, key: &str, receipt: &Receipt) -> Result<()> {
        let mut rows = self.rows.borrow_mut();
        let i = rows
            .iter()
            .position(|e| {
                e.mirror_key.as_deref() == Some(key)
                    && e.remote_id == receipt.id
                    && e.etag.as_ref() == Some(&receipt.etag)
            })
            .context("stale version")?;
        self.permit.as_ref().unwrap()()?;
        rows.remove(i);
        Ok(())
    }
}

#[test]
fn confirmed_review_keeps_the_exact_survivor_and_next_pass_writes_nothing() -> Result<()> {
    if calendar_sync_providers::BUILD_MODE != calendar_sync_providers::BuildMode::Standard {
        return Ok(());
    }
    let (_dir, s, r, source, w) = fixture()?;
    let src = std::slice::from_ref(&source);
    let keep = owned(&s, &r, &source, 0)?;
    let duplicate = owned(&s, &r, &source, 1)?;
    let mut writer = Calendar {
        rows: RefCell::new(vec![keep.clone(), duplicate]),
        permit: None,
    };
    let authority = tempfile::tempdir()?;
    let lease = coordination::testing_lease(authority.path())?;
    let tracked = s.tracked(&r.id)?;
    for t in tracked.values() {
        lease.adopt(&r.id, t, None)?;
    }
    let tracked = recover(&s, &r, &writer, &lease)?.confirmed;
    let project = |rows: &[Event]| projection(&s, &r, &Audience::Unknown, src, rows, &w, &mut None);
    assert!(project(&writer.rows.borrow())?.is_empty());
    let plan = managed::inspect(
        &s,
        &r,
        src,
        &writer.rows.borrow(),
        &w,
        true,
        Utc::now(),
        |_| false,
    )?;
    submit(&s, &plan, "retire")?;
    let changes = project(&writer.rows.borrow())?;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].action, Action::Remove);
    writer.rows.borrow_mut()[0].etag = Some("revised".into());
    assert!(apply(&s, &r, &mut writer, &changes, &lease, &tracked).is_err());
    assert_eq!(writer.rows.borrow().len(), 2);
    writer.rows.borrow_mut()[0] = keep.clone();
    apply(&s, &r, &mut writer, &changes, &lease, &tracked)?;
    assert_eq!(&*writer.rows.borrow(), &[keep]);
    assert_eq!(s.tracked(&r.id)?.len(), 1);
    let next = project(&writer.rows.borrow())?;
    assert!(next.iter().all(|v| v.action == Action::Keep));
    Ok(())
}
