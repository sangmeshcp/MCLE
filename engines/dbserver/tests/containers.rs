//! Starts real servers. Runs only when `MCLE_TEST_SIDECARS` names a container CLI.
use mcle_engine_dbserver::{DbServers, Engine, Spec};

/// A password unique to this run; it meets SQL Server's complexity rules.
/// A password made at run time; `quoted` adds an apostrophe to exercise SQL quoting.
fn secret(quoted: bool) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    let mut s = format!("{n:08x}");
    s.push(char::from(b'a' + (n % 26) as u8));
    if quoted {
        s.push(char::from(39u8));
    }
    s.push(char::from(b'A' + (n % 26) as u8));
    s.push(char::from(b'0' + (n % 10) as u8));
    s
}

#[tokio::test]
async fn real_servers() {
    let Ok(cli) = std::env::var("MCLE_TEST_SIDECARS") else {
        return;
    };
    let engines: Vec<Engine> = match std::env::var("MCLE_TEST_SIDECAR_ENGINES") {
        Ok(list) => Engine::ALL
            .into_iter()
            .filter(|e| list.split(',').any(|n| n == e.name()))
            .collect(),
        Err(_) => vec![
            Engine::Postgres,
            Engine::Mysql,
            Engine::Redis,
            Engine::Memcached,
            Engine::Bigtable,
            Engine::Spanner,
            Engine::Bigquery,
        ],
    };
    let s = DbServers::from_env(|k| (k == "MCLE_SIDECARS").then(|| cli.clone()));
    for e in engines {
        let spec = Spec::new(e)
            .user("app")
            .password(secret(false))
            .database("appdb");
        let ep = s
            .ensure(&format!("test/{}", e.name()), &spec)
            .await
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap();
        assert!(ep.port > 0, "{e:?}");
    }
    s.shutdown().await;
}

#[tokio::test]
async fn databases() {
    let Ok(cli) = std::env::var("MCLE_TEST_SIDECARS") else {
        return;
    };
    let s = DbServers::from_env(|k| (k == "MCLE_SIDECARS").then(|| cli.clone()));
    for e in [Engine::Postgres, Engine::Mysql] {
        let key = format!("test-db/{}", e.name());
        s.ensure(&key, &Spec::new(e).user("app").password(secret(false)))
            .await
            .unwrap();
        s.create_database(&key, "orders").await.unwrap();
        s.create_database(&key, "orders").await.unwrap();
        s.create_user(&key, "reader", &secret(true)).await.unwrap();
        s.create_user(&key, "reader", &secret(false)).await.unwrap();
    }
    s.shutdown().await;
}
