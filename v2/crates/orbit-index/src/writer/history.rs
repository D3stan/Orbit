use super::{Connection, Result};
use rusqlite::params;

fn root_path(volume: &str) -> String {
    if volume.len() == 2 && volume.ends_with(':') {
        format!(r"{volume}\")
    } else {
        volume.to_owned()
    }
}

pub(super) fn snapshot(db: &Connection, volume: &str, day: i64) -> Result<()> {
    db.execute("DELETE FROM history WHERE day<=?1-35 OR day=?1", [day])?;
    // Every ancestor of a >=1 MiB folder qualifies too. Walk just the covering
    // partial index, even for a folder with millions of direct file children.
    db.execute(
        r"WITH RECURSIVE folders(id,path,bytes) AS (
            SELECT id,?2,bytes FROM nodes WHERE id=5
            UNION ALL
            SELECT n.id,rtrim(f.path,'\') || '\' || n.name,n.bytes
            FROM folders f CROSS JOIN nodes n INDEXED BY nodes_history ON n.parent=f.id
            WHERE n.dir=1 AND n.bytes>=1048576 AND n.id<>5
        )
        INSERT INTO history(day,id,path,bytes) SELECT ?1,id,path,bytes FROM folders",
        params![day, root_path(volume)],
    )?;
    Ok(())
}
