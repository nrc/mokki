#[derive(Debug, Clone, Default)]
pub enum Data {
    Table(Table),
    //Tree,
    #[default]
    None,
}

#[derive(Debug, Clone)]
pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}
