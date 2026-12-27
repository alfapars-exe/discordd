package repository

import (
	"context"
	"encoding/json"

	"github.com/argeinfina/hichat/database"
)

// FilterExisting returns the given group ids that still have a group, in no
// particular order. A deleted group leaves no row, so an id missing from the
// answer was deleted, whether by its last member leaving or with an account.
func (r *sqliteGroupDMRepo) FilterExisting(ctx context.Context, groupIDs []string) ([]string, error) {
	existing := make([]string, 0, len(groupIDs))
	if len(groupIDs) == 0 {
		return existing, nil
	}
	ids, err := json.Marshal(groupIDs)
	if err != nil {
		return nil, err
	}
	query := `SELECT id FROM group_dm_channels WHERE id IN (SELECT value FROM json_each(?))`
	if database.IsPostgres(r.db) {
		query = `SELECT id FROM group_dm_channels WHERE id IN (SELECT jsonb_array_elements_text(CAST(? AS jsonb)))`
	}
	rows, err := r.db.QueryContext(ctx, query, string(ids))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		existing = append(existing, id)
	}
	return existing, rows.Err()
}
