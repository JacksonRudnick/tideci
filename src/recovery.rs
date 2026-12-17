use std::error::Error;
use std::io::IsTerminal;

use tokio::runtime::Runtime;

use crate::{config, db, web};

async fn pool() -> Result<sqlx::SqlitePool, Box<dyn Error>> {
    let data = config::data_dir();
    if !data.join("tideci.db").is_file() {
        return Err("no tideci database exists in the data folder".into());
    }
    db::open(&data).await
}

pub fn set_base_url(value: &str) -> Result<(), Box<dyn Error>> {
    let value = web::validate_base_url(value)?;
    Runtime::new()?.block_on(async {
        let pool = pool().await?;
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&pool)
            .await?;
        if users != 1 {
            return Err("setup must be completed first".into());
        }
        db::settings::set(&pool, "base_url", &value).await?;
        println!("Base URL updated.");
        Ok(())
    })
}

pub fn reset_password() -> Result<(), Box<dyn Error>> {
    if !std::io::stdin().is_terminal() {
        return Err("password reset requires an interactive terminal".into());
    }
    let password = rpassword::prompt_password("New password: ")?;
    web::validate_password(&password)?;
    let confirmation = rpassword::prompt_password("Confirm password: ")?;
    if password != confirmation {
        return Err("passwords do not match".into());
    }
    let hash = web::hash_password(&password)?;
    Runtime::new()?.block_on(async {
        let pool = pool().await?;
        let mut tx = pool.begin().await?;
        let updated = sqlx::query("UPDATE users SET password_hash = ?")
            .bind(hash)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err("expected exactly one user; setup may not be complete".into());
        }
        sqlx::query("DELETE FROM sessions")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        println!("Password reset; all sessions revoked.");
        Ok(())
    })
}
