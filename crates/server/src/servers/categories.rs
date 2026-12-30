//! categoryService's writes (services/category_service.go) over
//! repository/sqlite_category.go.

use super::positions::PositionUpdate;
use super::repo::{self, Category};
use super::{Servers, ServersResult, internal, json_array};
use crate::auth::validate::contains_steering_chars;
use crate::goresp::{GoError, Sentinel};

/// CreateCategoryRequest.Validate / UpdateCategoryRequest.Validate: the
/// trimmed name, or the ErrBadRequest the service wraps.
pub fn validate_name(name: &str) -> Result<String, GoError> {
    let name = name.trim_matches(char::is_whitespace).to_string();
    let n = name.chars().count();
    if !(1..=50).contains(&n) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "category name must be between 1 and 50 characters",
        ));
    }
    if contains_steering_chars(&name) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "category name contains disallowed control or formatting characters",
        ));
    }
    Ok(name)
}

fn not_in_server() -> GoError {
    GoError::new(Sentinel::NotFound, "category not found")
}

impl Servers {
    /// categoryService.Create.
    pub async fn create_category(&self, server_id: &str, name: &str) -> ServersResult<String> {
        let name = validate_name(name)?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let max = repo::category_max_position(&mut conn, server_id)
            .await
            .map_err(|e| crate::goresp::internal("failed to get max position", e))?;
        let mut category = Category {
            id: crate::auth::repo::random_hex(8),
            server_id: server_id.to_string(),
            name,
            position: max.wrapping_add(1),
            created_at: None,
        };
        repo::create_category(&mut conn, &mut category)
            .await
            .map_err(|e| crate::goresp::internal("failed to create category", e))?;
        let json = category.to_json();
        self.hub
            .to_server(server_id, "category_create", || json.clone());
        Ok(json)
    }

    /// The category if it is in this server: GetByID then the ServerID check.
    async fn own_category(
        conn: &mut sqlx::PgConnection,
        server_id: &str,
        id: &str,
    ) -> ServersResult<Category> {
        let category = repo::category_by_id(conn, id)
            .await
            .map_err(internal)?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        if category.server_id != server_id {
            return Err(not_in_server());
        }
        Ok(category)
    }

    /// categoryService.Update.
    pub async fn update_category(
        &self,
        server_id: &str,
        id: &str,
        name: Option<&str>,
    ) -> ServersResult<String> {
        let name = name.map(validate_name).transpose()?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut category = Self::own_category(&mut conn, server_id, id).await?;
        if let Some(name) = name {
            category.name = name;
        }
        let updated = repo::rename_category(&mut conn, &category.id, &category.name)
            .await
            .map_err(internal)?;
        if !updated {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let json = category.to_json();
        self.hub
            .to_server(server_id, "category_update", || json.clone());
        Ok(json)
    }

    /// categoryService.Reorder.
    pub async fn reorder_categories(
        &self,
        server_id: &str,
        items: &[PositionUpdate],
    ) -> ServersResult<String> {
        if items.is_empty() {
            return Err(GoError::new(Sentinel::BadRequest, "items cannot be empty"));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        for item in items {
            Self::own_category(&mut conn, server_id, &item.id).await?;
        }
        if let Some(missing) = repo::category_positions(&mut conn, items)
            .await
            .map_err(internal)?
        {
            return Err(GoError::chain(
                Sentinel::NotFound,
                format!("failed to update category positions: not found: category {missing}"),
            ));
        }
        self.hub
            .to_server(server_id, "category_reorder", || "null".to_string());
        let categories = repo::categories_by_server(&mut conn, server_id)
            .await
            .map_err(internal)?;
        Ok(json_array(categories.iter().map(Category::to_json)))
    }

    /// categoryService.Delete.
    pub async fn delete_category(&self, server_id: &str, id: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::own_category(&mut conn, server_id, id).await?;
        if !repo::delete_category(&mut conn, id)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        self.hub.to_server(server_id, "category_delete", || {
            crate::goresp::Obj::new().str("id", id).finish()
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_validate_like_go() {
        assert_eq!(validate_name("  General \u{3000}").unwrap(), "General");
        assert_eq!(validate_name(&"é".repeat(50)).unwrap().chars().count(), 50);
        let too_long = validate_name(&"é".repeat(51)).unwrap_err();
        assert_eq!(
            too_long.message(),
            "bad request: category name must be between 1 and 50 characters"
        );
        assert!(validate_name(" \t\n").is_err());
        assert_eq!(
            validate_name("a\u{202e}b").unwrap_err().message(),
            "bad request: category name contains disallowed control or formatting characters"
        );
    }
}
