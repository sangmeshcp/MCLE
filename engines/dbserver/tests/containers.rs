//! Starts real servers. Runs only when `MCLE_TEST_SIDECARS` names a container CLI.
use mcle_engine_dbserver::{DbServers, Engine, Spec};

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
        ],
    };
    let s = DbServers::from_env(|k| (k == "MCLE_SIDECARS").then(|| cli.clone()));
    for e in engines {
        let spec = Spec::new(e)
            .user("app")
            .password("Secret-pw1")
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
        s.ensure(&key, &Spec::new(e).user("app").password("pw"))
            .await
            .unwrap();
        s.create_database(&key, "orders").await.unwrap();
        s.create_database(&key, "orders").await.unwrap();
        s.create_user(&key, "reader", "it's-pw").await.unwrap();
        s.create_user(&key, "reader", "new-pw").await.unwrap();
    }
    s.shutdown().await;
}
