//! Reads tables of an SQLite file, which is what Lightroom keeps its catalog in. Read only, without
//! indexes and queries, and one page at a time, because catalogs are large.
//!
//! The format: <https://www.sqlite.org/fileformat2.html>

use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};

/// Pages in memory at a time.
const CACHED: usize = 256;
const MAX_DEPTH: usize = 20;
/// Much more than any real value.
const MAX_BYTES: usize = 64 << 20;

pub struct Database {
    file: File,
    page_size: usize,
    /// Without what is reserved at the end of each page.
    usable: usize,
    pages: HashMap<u32, Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Integer(i64),
    Real(f64),
    /// Not always text: Lightroom also puts other things there.
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl Value {
    pub fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(v) => Some(*v),
            _ => None,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) => std::str::from_utf8(text).unwrap_or_default(),
            _ => "",
        }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(bytes) | Self::Blob(bytes) => bytes,
            _ => &[],
        }
    }
}

pub struct Table {
    root: u32,
    columns: Vec<String>,
}

impl Table {
    /// Where a column is in the rows.
    pub fn column(&self, name: &str) -> Result<usize> {
        let found = self.columns.iter().position(|column| column == name);
        found.with_context(|| format!("The catalog has no {name}"))
    }
}

/// Its number and its values. The number is also the value of an `INTEGER PRIMARY KEY`, which is
/// null in the row itself.
pub type Row = (i64, Vec<Value>);

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("Can't read {}", path.display()))?;
        let mut head = [0; 100];
        file.read_exact(&mut head).context("The catalog is empty")?;
        ensure!(head.starts_with(b"SQLite format 3\0"), "Not a catalog");
        ensure!(number(&head, 56, 4)? == 1, "The catalog uses another kind of text");
        let page_size = match number(&head, 16, 2)? as usize {
            1 => 65536,
            size => size,
        };
        ensure!(page_size.is_power_of_two() && page_size >= 512, "The catalog is damaged");
        let usable = page_size - usize::from(head[20]);
        ensure!(usable >= 480, "The catalog is damaged");
        Ok(Self { file, page_size, usable, pages: HashMap::new() })
    }

    pub fn table(&mut self, name: &str) -> Result<Table> {
        let mut found = None;
        // The first page has the list of tables: type, name, table, root page, SQL.
        self.rows(1, &mut |_, row| {
            if row.len() >= 5 && row[0].text() == "table" && row[1].text() == name {
                found = Some(Table {
                    root: row[3].integer().unwrap_or(0) as u32,
                    columns: columns(row[4].text()),
                });
            }
            Ok(())
        })?;
        found.with_context(|| format!("The catalog has no {name}"))
    }

    /// Calls `f` with every row.
    pub fn each(&mut self, table: &Table, mut f: impl FnMut(Row)) -> Result<()> {
        self.rows(table.root, &mut |id, row| {
            f((id, row));
            Ok(())
        })
    }

    /// The row with this number.
    pub fn get(&mut self, table: &Table, id: i64) -> Result<Option<Vec<Value>>> {
        let mut page = table.root;
        for _ in 0..MAX_DEPTH {
            let bytes = self.page(page)?;
            let node = Node::parse(&bytes, page)?;
            if node.is_leaf {
                for cell in 0..node.cells {
                    let (row_id, row) = self.row(&bytes, node.cell(&bytes, cell)?, Some(id))?;
                    if row_id == id {
                        return Ok(row);
                    }
                }
                return Ok(None);
            }
            page = node.last;
            for cell in 0..node.cells {
                let at = node.cell(&bytes, cell)?;
                if id <= varint(&bytes, at + 4)?.0 {
                    page = number(&bytes, at, 4)? as u32;
                    break;
                }
            }
        }
        bail!("The catalog is damaged")
    }

    fn rows(&mut self, root: u32, f: &mut dyn FnMut(i64, Vec<Value>) -> Result<()>) -> Result<()> {
        let mut open = vec![(root, 0)];
        while let Some((page, depth)) = open.pop() {
            ensure!(depth < MAX_DEPTH, "The catalog is damaged");
            let bytes = self.page(page)?;
            let node = Node::parse(&bytes, page)?;
            if node.is_leaf {
                for cell in 0..node.cells {
                    let (id, row) = self.row(&bytes, node.cell(&bytes, cell)?, None)?;
                    f(id, row.unwrap_or_default())?;
                }
                continue;
            }
            // The first one has to come out first.
            open.push((node.last, depth + 1));
            for cell in (0..node.cells).rev() {
                let at = node.cell(&bytes, cell)?;
                open.push((number(&bytes, at, 4)? as u32, depth + 1));
            }
        }
        Ok(())
    }

    /// The row at `at`. If it isn't the `wanted` one, only its number.
    fn row(&mut self, page: &[u8], at: usize, wanted: Option<i64>) -> Result<(i64, Option<Vec<Value>>)> {
        let (size, at) = varint(page, at)?;
        let (id, at) = varint(page, at)?;
        if wanted.is_some_and(|wanted| wanted != id) {
            return Ok((id, None));
        }
        let size = usize::try_from(size).ok().filter(|size| *size <= MAX_BYTES);
        let size = size.context("The catalog is damaged")?;
        // Long rows go on in other pages.
        let most = self.usable - 35;
        let here = if size <= most {
            size
        } else {
            let least = (self.usable - 12) * 32 / 255 - 23;
            let fits = least + (size - least) % (self.usable - 4);
            if fits <= most { fits } else { least }
        };
        let mut row = slice(page, at, here)?.to_vec();
        if here < size {
            let mut next = number(page, at + here, 4)? as u32;
            while row.len() < size {
                let more = self.page(next)?;
                next = number(&more, 0, 4)? as u32;
                let count = (size - row.len()).min(self.usable - 4);
                row.extend_from_slice(slice(&more, 4, count)?);
            }
        }
        Ok((id, Some(values(&row)?)))
    }

    fn page(&mut self, index: u32) -> Result<Vec<u8>> {
        if let Some(page) = self.pages.get(&index) {
            return Ok(page.clone());
        }
        ensure!(index > 0, "The catalog is damaged");
        let mut page = vec![0; self.page_size];
        let place = u64::from(index - 1) * self.page_size as u64;
        self.file.seek(SeekFrom::Start(place))?;
        self.file.read_exact(&mut page).context("The catalog is damaged")?;
        if self.pages.len() >= CACHED {
            self.pages.clear();
        }
        self.pages.insert(index, page.clone());
        Ok(page)
    }
}

/// A page of a table's tree.
struct Node {
    is_leaf: bool,
    cells: usize,
    /// Where the list of cells starts.
    list: usize,
    /// The page after the last cell.
    last: u32,
}

impl Node {
    fn parse(page: &[u8], index: u32) -> Result<Self> {
        let start = if index == 1 { 100 } else { 0 };
        let is_leaf = match page[start] {
            13 => true,
            5 => false,
            _ => bail!("The catalog is damaged"),
        };
        Ok(Self {
            is_leaf,
            cells: number(page, start + 3, 2)? as usize,
            list: start + if is_leaf { 8 } else { 12 },
            last: if is_leaf { 0 } else { number(page, start + 8, 4)? as u32 },
        })
    }

    fn cell(&self, page: &[u8], index: usize) -> Result<usize> {
        Ok(number(page, self.list + index * 2, 2)? as usize)
    }
}

fn values(row: &[u8]) -> Result<Vec<Value>> {
    let (head, mut kinds) = varint(row, 0)?;
    let head = usize::try_from(head).context("The catalog is damaged")?;
    let (mut at, mut values) = (head, Vec::new());
    while kinds < head {
        let (kind, next) = varint(row, kinds)?;
        kinds = next;
        let integer = |size: usize| -> Result<i64> {
            let unused = 64 - 8 * size as u32;
            Ok((number(row, at, size)? << unused) as i64 >> unused)
        };
        let (value, size) = match kind {
            0 => (Value::Null, 0),
            1..=4 => (Value::Integer(integer(kind as usize)?), kind as usize),
            5 => (Value::Integer(integer(6)?), 6),
            6 => (Value::Integer(integer(8)?), 8),
            7 => (Value::Real(f64::from_bits(number(row, at, 8)?)), 8),
            8 | 9 => (Value::Integer(kind - 8), 0),
            12.. => {
                let size = (kind - 12) as usize / 2;
                let bytes = slice(row, at, size)?;
                let value = if kind % 2 == 0 {
                    Value::Blob(bytes.to_vec())
                } else {
                    Value::Text(bytes.to_vec())
                };
                (value, size)
            }
            _ => bail!("The catalog is damaged"),
        };
        values.push(value);
        at += size;
    }
    Ok(values)
}

/// The names in `CREATE TABLE name(a INTEGER, b TEXT)`.
fn columns(sql: &str) -> Vec<String> {
    let mut depth = 0;
    let start = sql.find('(').map_or(sql.len(), |at| at + 1);
    let parts = sql[start..].split(|c| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0
    });
    let name = |part: &str| part.split_whitespace().next().map(|name| name.trim_matches('"').to_owned());
    parts.filter_map(name).collect()
}

fn slice(bytes: &[u8], at: usize, size: usize) -> Result<&[u8]> {
    let end = at.checked_add(size);
    end.and_then(|end| bytes.get(at..end)).context("The catalog is damaged")
}

/// `size` bytes, the highest first.
fn number(bytes: &[u8], at: usize, size: usize) -> Result<u64> {
    Ok(slice(bytes, at, size)?.iter().fold(0, |all, byte| all << 8 | u64::from(*byte)))
}

/// A number of up to nine bytes, and where the next thing is.
fn varint(bytes: &[u8], at: usize) -> Result<(i64, usize)> {
    let mut value = 0u64;
    for i in 0..9 {
        let byte = number(bytes, at + i, 1)?;
        if i == 8 {
            return Ok(((value << 8 | byte) as i64, at + 9));
        }
        value = value << 7 | byte & 0x7f;
        if byte < 0x80 {
            return Ok((value as i64, at + i + 1));
        }
    }
    unreachable!("the ninth byte is the last")
}

/// A small file with one table `docs(id INTEGER PRIMARY KEY, name TEXT, content BLOB)`, for tests.
/// Rows have to be short enough for one page each, and long ones go on in other pages.
#[cfg(test)]
pub(crate) fn example(rows: &[(i64, &str, &[u8])]) -> Vec<u8> {
    const SIZE: usize = 512;
    let int = |v: u64| {
        let mut bytes = vec![(v & 0x7f) as u8];
        let mut v = v >> 7;
        while v > 0 {
            bytes.insert(0, (v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        bytes
    };
    let leaf = |start: usize, id: i64, row: Vec<u8>, pages: &mut Vec<Vec<u8>>| {
        let most = SIZE - 35;
        let least = (SIZE - 12) * 32 / 255 - 23;
        let mut here = row.len();
        if here > most {
            here = least + (row.len() - least) % (SIZE - 4);
            if here > most {
                here = least;
            }
        }
        let mut cell = [int(row.len() as u64), int(id as u64), row[..here].to_vec()].concat();
        let rest: Vec<&[u8]> = row[here..].chunks(SIZE - 4).collect();
        if !rest.is_empty() {
            cell.extend((pages.len() as u32 + 1).to_be_bytes());
        }
        for (i, part) in rest.iter().enumerate() {
            let next = if i + 1 < rest.len() { pages.len() as u32 + 2 } else { 0 };
            let mut page = [&next.to_be_bytes()[..], part].concat();
            page.resize(SIZE, 0);
            pages.push(page);
        }
        let mut page = vec![0; SIZE];
        let at = SIZE - cell.len();
        page[start] = 13;
        page[start + 4] = 1;
        page[start + 8..start + 10].copy_from_slice(&(at as u16).to_be_bytes());
        page[at..].copy_from_slice(&cell);
        page
    };
    let record = |kinds: &[u64], data: &[&[u8]]| {
        let kinds = kinds.iter().flat_map(|kind| int(*kind)).collect::<Vec<_>>();
        [vec![kinds.len() as u8 + 1], kinds, data.concat()].concat()
    };
    // Page 1 is the list of tables, page 2 the root.
    let mut pages = vec![Vec::new(), Vec::new()];
    let sql = "CREATE TABLE docs(id INTEGER PRIMARY KEY, name TEXT DEFAULT (1, 2), content BLOB)";
    let text = |t: &str| t.len() as u64 * 2 + 13;
    let kinds = [text("table"), text("docs"), text("docs"), 1, text(sql)];
    let row = record(&kinds, &[b"table", b"docs", b"docs", &[2], sql.as_bytes()]);
    let mut first = leaf(100, 1, row, &mut pages);
    first[..16].copy_from_slice(b"SQLite format 3\0");
    first[16..18].copy_from_slice(&(SIZE as u16).to_be_bytes());
    first[59] = 1;
    pages[0] = first;
    let mut children = Vec::new();
    for (id, name, content) in rows {
        let row = record(&[0, text(name), content.len() as u64 * 2 + 12], &[name.as_bytes(), content]);
        let page = leaf(0, *id, row, &mut pages);
        pages.push(page);
        children.push((*id, pages.len() as u32));
    }
    let (_, last) = children.pop().unwrap();
    let mut root = vec![0; SIZE];
    root[0] = 5;
    root[4] = children.len() as u8;
    root[8..12].copy_from_slice(&last.to_be_bytes());
    let mut end = SIZE;
    for (i, (id, page)) in children.iter().enumerate() {
        let cell = [page.to_be_bytes().to_vec(), int(*id as u64)].concat();
        end -= cell.len();
        root[end..end + cell.len()].copy_from_slice(&cell);
        root[12 + i * 2..14 + i * 2].copy_from_slice(&(end as u16).to_be_bytes());
    }
    pages[1] = root;
    pages.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str, bytes: &[u8]) -> Result<Database> {
        let path = std::env::temp_dir().join(format!("latent-sqlite-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let database = Database::open(&path);
        // Windows keeps the file until it is closed.
        let _ = std::fs::remove_file(&path);
        database
    }

    #[test]
    fn reads_rows_that_span_pages() {
        let long: Vec<u8> = (0..3000).map(|i| i as u8).collect();
        let bytes = example(&[(3, "a", b"xyz"), (200, "b", &long), (70_000, "c", b"")]);
        let mut database = open("rows", &bytes).unwrap();
        let table = database.table("docs").unwrap();
        assert_eq!(table.columns, ["id", "name", "content"]);
        assert_eq!(table.column("content").unwrap(), 2);
        let mut rows = Vec::new();
        database.each(&table, |(id, row)| rows.push((id, row[1].text().to_owned()))).unwrap();
        assert_eq!(rows, [(3, "a".into()), (200, "b".into()), (70_000, "c".into())]);
        assert_eq!(database.get(&table, 200).unwrap().unwrap()[2], Value::Blob(long));
        assert_eq!(database.get(&table, 70_000).unwrap().unwrap()[2], Value::Blob(vec![]));
        assert!(database.get(&table, 4).unwrap().is_none());
        assert!(database.table("no").is_err());
    }

    #[test]
    fn damaged_files_are_errors() {
        assert!(open("empty", b"").is_err());
        assert!(open("other", &[7; 4096]).is_err());
        let good = example(&[(3, "a", &[1; 900]), (4, "b", &[1; 900])]);
        for at in (100..good.len()).step_by(3) {
            let mut bytes = good.clone();
            bytes[at] ^= 0xff;
            let Ok(mut database) = open("damaged", &bytes) else { continue };
            // Anything but a panic or an endless loop.
            if let Ok(table) = database.table("docs") {
                let _ = database.each(&table, |_| {});
                let _ = database.get(&table, 4);
            }
        }
    }
}
