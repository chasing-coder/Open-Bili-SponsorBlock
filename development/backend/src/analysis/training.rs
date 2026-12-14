use std::{path::PathBuf, time::Duration};

use obsb_training_feedback::{Store, probe};
use tokio::time::sleep;

use crate::{api::ApiError, db::Db};

pub fn start(db: Db, path: PathBuf) -> Store {
    let store = Store::new(path);
    tokio::spawn(relay(db, store.clone()));
    store
}

async fn relay(db: Db, store: Store) {
    let mut initialized = false;
    loop {
        let result = if initialized {
            forward(&db, &store).await
        } else {
            let destination = store.clone();
            tokio::task::spawn_blocking(move || destination.initialize())
                .await
                .map_err(ApiError::internal)
                .and_then(|result| result.map_err(ApiError::internal))
                .map(|()| {
                    initialized = true;
                    0
                })
        };
        match result {
            Ok(probe::BATCH_SIZE) => continue,
            Ok(_) => sleep(Duration::from_secs(1)).await,
            Err(_) => sleep(Duration::from_secs(5)).await,
        }
    }
}

async fn forward(db: &Db, store: &Store) -> Result<usize, ApiError> {
    let batch = db
        .read(|connection| Ok(probe::pending(connection)?))
        .await?;
    if batch.is_empty() {
        return Ok(0);
    }
    let store = store.clone();
    let ids = tokio::task::spawn_blocking(move || store.accept(batch))
        .await
        .map_err(ApiError::internal)??;
    let count = ids.len();
    db.write(move |connection| Ok(probe::acknowledge(connection, &ids)?))
        .await?;
    Ok(count)
}
