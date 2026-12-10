//! Port of `metrics/config.go`.

/// Go `metrics.Config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
    pub enabled_expensive: bool,
    pub http: String,
    pub port: i64,
    pub enable_influx_db: bool,
    pub influx_db_endpoint: String,
    pub influx_db_database: String,
    pub influx_db_username: String,
    pub influx_db_password: String,
    pub influx_db_tags: String,
}

impl Default for Config {
    /// Go `DefaultConfig`.
    fn default() -> Config {
        Config {
            enabled: false,
            enabled_expensive: false,
            http: "127.0.0.1".into(),
            port: 6060,
            enable_influx_db: false,
            influx_db_endpoint: "http://localhost:8086".into(),
            influx_db_database: "geth".into(),
            influx_db_username: "test".into(),
            influx_db_password: "test".into(),
            influx_db_tags: "host=localhost".into(),
        }
    }
}
