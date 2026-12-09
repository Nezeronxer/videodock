#[derive(Debug)]
pub enum AttestationRetryable {
    Failed,
    Timeout,
}
impl std::fmt::Display for AttestationRetryable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Failed => "Google не подтвердил анонимную проверку; повторите загрузку",
            Self::Timeout => "Проверка Google превысила время ожидания",
        })
    }
}
impl std::error::Error for AttestationRetryable {}
