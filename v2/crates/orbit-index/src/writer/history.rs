use super::{Connection, Result, check, table_exists, tree::Affected};
use rusqlite::params;
use std::sync::atomic::AtomicBool;

fn root_path(volume: &str) -> String {
    if volume.len() == 2 && volume.ends_with(':') {
        format!(r"{volume}\")
    } else {
        volume.to_owned()
    }
}

// All three INSERTs select the current folder as n. Only a Fast index has
// directory identities; legacy and Standard snapshots retain the old shape.
fn identity(db: &Connection) -> Result<(&'static str, &'static str)> {
    Ok(if table_exists(db, "ntfs_directories")? {
        (
            ",sequence",
            ",(SELECT sequence FROM ntfs_directories WHERE id=n.id)",
        )
    } else {
        ("", "")
    })
}

pub(super) fn snapshot(db: &Connection, volume: &str, day: i64) -> Result<()> {
    db.execute("DELETE FROM history WHERE day<=?1-35 OR day=?1", [day])?;
    let (column, sequence) = identity(db)?;
    // Every ancestor of a >=1 MiB folder qualifies too. Walk just the covering
    // partial index, even for a folder with millions of direct file children.
    db.execute(
        &format!(r"WITH RECURSIVE folders(id,path,bytes) AS (
            SELECT id,?2,bytes FROM nodes WHERE id=5
            UNION ALL
            SELECT n.id,rtrim(f.path,'\') || '\' || n.name,n.bytes
            FROM folders f CROSS JOIN nodes n INDEXED BY nodes_history ON n.parent=f.id
            WHERE n.dir=1 AND n.bytes>=1048576 AND n.id<>5
        )
        INSERT INTO history(day,id,path,bytes{column}) SELECT ?1,id,path,bytes{sequence} FROM folders n"),
        params![day, root_path(volume)],
    )?;
    Ok(())
}

pub(super) fn refresh(
    db: &Connection,
    volume: &str,
    day: i64,
    affected: Affected,
    cancel: &AtomicBool,
) -> Result<()> {
    if affected.order.is_empty() && affected.removed.is_empty() {
        return Ok(());
    }
    let path = root_path(volume);
    let (column, sequence) = identity(db)?;
    let mut remove = db.prepare("DELETE FROM history WHERE day=?1 AND id=?2")?;
    for id in affected.removed {
        check(cancel)?;
        remove.execute([day, id])?;
    }
    let mut insert = db.prepare(&format!(
        r"INSERT INTO history(day,id,path,bytes{column})
          SELECT ?1,n.id,CASE WHEN n.id=5 THEN ?3 ELSE rtrim(p.path,'\') || '\' || n.name END,n.bytes{sequence}
          FROM nodes n LEFT JOIN history p ON p.day=?1 AND p.id=n.parent
          WHERE n.id=?2 AND (n.id=5 OR n.bytes>=1048576)",
    ))?;
    // A newly qualifying child needs its parent's updated history row first.
    for id in affected.order.into_iter().rev() {
        check(cancel)?;
        remove.execute([day, id])?;
        insert.execute(params![day, id, path])?;
    }
    if !affected.moved.is_empty() {
        let mut repath = db.prepare(&format!(
            r"WITH RECURSIVE folders(id,path,bytes) AS (
                SELECT id,path,bytes FROM history WHERE day=?1 AND id=?2
                UNION ALL
                SELECT n.id,rtrim(f.path,'\') || '\' || n.name,n.bytes
                FROM folders f CROSS JOIN nodes n INDEXED BY nodes_history ON n.parent=f.id
                WHERE n.dir=1 AND n.bytes>=1048576 AND n.id<>5
            )
            INSERT OR REPLACE INTO history(day,id,path,bytes{column})
            SELECT ?1,id,path,bytes{sequence} FROM folders n WHERE id<>?2",
        ))?;
        for id in affected.moved {
            check(cancel)?;
            repath.execute([day, id])?;
        }
    }
    Ok(())
}
