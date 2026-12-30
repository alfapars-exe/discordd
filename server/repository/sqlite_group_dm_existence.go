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
	query := `SELECT id FROM group_dm_channels WHERE id IN (SELECT value FROM json_each(?))`
	if database.IsPostgres(r.db) {
		query = `SELECT id FROM group_dm_channels WHERE id IN (SELECT jsonb_array_elements_text(CAST(? AS jsonb)))`
	}
	return r.selectExisting(ctx, query, groupIDs)
}

// FilterExistingMessages returns the given ids that still have a channel,
// 1:1 or group message, in no particular order. Deleting a message, or the
// channel or server it was in, removes its row.
func (r *sqliteGroupDMRepo) FilterExistingMessages(ctx context.Context, messageIDs []string) ([]string, error) {
	query := `WITH asked(id) AS (SELECT value FROM json_each(?))
		SELECT id FROM messages WHERE id IN (SELECT id FROM asked)
		UNION ALL SELECT id FROM dm_messages WHERE id IN (SELECT id FROM asked)
		UNION ALL SELECT id FROM group_dm_messages WHERE id IN (SELECT id FROM asked)`
	if database.IsPostgres(r.db) {
		query = `WITH asked(id) AS (SELECT jsonb_array_elements_text(CAST(? AS jsonb)))
		SELECT id FROM messages WHERE id IN (SELECT id FROM asked)
		UNION ALL SELECT id FROM dm_messages WHERE id IN (SELECT id FROM asked)
		UNION ALL SELECT id FROM group_dm_messages WHERE id IN (SELECT id FROM asked)`
	}
	return r.selectExisting(ctx, query, messageIDs)
}

// selectExisting runs one of the constant queries above, whose only argument
// is the JSON list of the asked ids.
func (r *sqliteGroupDMRepo) selectExisting(ctx context.Context, query string, asked []string) ([]string, error) {
	existing := make([]string, 0, len(asked))
	if len(asked) == 0 {
		return existing, nil
	}
	ids, err := json.Marshal(asked)
	if err != nil {
		return nil, err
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
