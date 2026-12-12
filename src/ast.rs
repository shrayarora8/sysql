#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub time: u64,
    pub pid: u32,
    pub name: String,
    pub user: String,
    // connections only, empty for processes
    pub remote_ip: String,
    pub remote_port: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cond {
    pub column: String,
    pub op: Op,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub table: String,
    pub conds: Vec<Cond>,
    pub seconds: u64,
    pub count: bool, // RECORD COUNT(*): only the counts leave the kernel
    pub group_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub columns: Vec<String>, // COUNT(*) is the column "count"
    pub table: String,
    pub during: Option<u64>, // DURING LAST, in seconds
    pub conds: Vec<Cond>,
    pub group_by: Vec<String>,
    pub order_by: Option<Order>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub column: String,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordRun {
    pub rule: Record,
    pub start: u64,
    // None: the recording never finished (interrupted, or still running)
    pub end: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Record(Record),
    Select(Select),
}
