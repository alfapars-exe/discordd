package services

import (
	"context"
	"fmt"

	"github.com/argeinfina/hichat/pkg"
)

// MaxDeletedGroupLookup bounds one DeletedGroups call.
const MaxDeletedGroupLookup = 100

func validGroupLookupID(id string) bool {
	if len(id) == 0 || len(id) > 128 {
		return false
	}
	for _, c := range []byte(id) {
		if (c < 'a' || c > 'z') && (c < 'A' || c > 'Z') && (c < '0' || c > '9') && c != '-' && c != '_' {
			return false
		}
	}
	return true
}

// DeletedGroups returns the ids that no longer have a group, each once and in
// the order asked. Former members have no other way to learn that a group they
// left was deleted later; their devices drop its decrypted messages on this
// answer, so any doubt must be an error and never a deleted id.
func (s *groupDMService) DeletedGroups(ctx context.Context, groupIDs []string) ([]string, error) {
	if len(groupIDs) > MaxDeletedGroupLookup {
		return nil, fmt.Errorf("%w: at most %d group_ids", pkg.ErrBadRequest, MaxDeletedGroupLookup)
	}
	for _, id := range groupIDs {
		if !validGroupLookupID(id) {
			return nil, fmt.Errorf("%w: invalid group_ids", pkg.ErrBadRequest)
		}
	}
	existing, err := s.groups.FilterExisting(ctx, groupIDs)
	if err != nil {
		return nil, err
	}
	seen := make(map[string]struct{}, len(groupIDs))
	for _, id := range existing {
		seen[id] = struct{}{}
	}
	deleted := make([]string, 0, len(groupIDs))
	for _, id := range groupIDs {
		if _, skip := seen[id]; !skip {
			seen[id] = struct{}{}
			deleted = append(deleted, id)
		}
	}
	return deleted, nil
}
