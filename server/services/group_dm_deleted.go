package services

import (
	"context"
	"fmt"

	"github.com/argeinfina/hichat/pkg"
)

// MaxDeletedGroupLookup bounds one DeletedGroups call.
const MaxDeletedGroupLookup = 100

// MaxDeletedMessageLookup bounds one DeletedMessages call. A device asks about
// every direct message it has decrypted, so a call carries more ids.
const MaxDeletedMessageLookup = 500

func validLookupID(id string) bool {
	if id == "" || len(id) > 128 {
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
	return missingIDs(ctx, groupIDs, "group_ids", MaxDeletedGroupLookup, s.groups.FilterExisting)
}

// DeletedMessages is DeletedGroups for 1:1 and group messages alike. A device
// that was offline when a message was deleted never got the event. An id is
// looked up among both kinds, whoever may read it: it is reported only when
// neither has it, so a mixed-up kind or a lost membership keeps the text.
func (s *groupDMService) DeletedMessages(ctx context.Context, messageIDs []string) ([]string, error) {
	return missingIDs(ctx, messageIDs, "message_ids", MaxDeletedMessageLookup, s.groups.FilterExistingMessages)
}

func missingIDs(ctx context.Context, ids []string, field string, limit int, filterExisting func(context.Context, []string) ([]string, error)) ([]string, error) {
	if len(ids) > limit {
		return nil, fmt.Errorf("%w: at most %d %s", pkg.ErrBadRequest, limit, field)
	}
	for _, id := range ids {
		if !validLookupID(id) {
			return nil, fmt.Errorf("%w: invalid %s", pkg.ErrBadRequest, field)
		}
	}
	existing, err := filterExisting(ctx, ids)
	if err != nil {
		return nil, err
	}
	seen := make(map[string]struct{}, len(ids))
	for _, id := range existing {
		seen[id] = struct{}{}
	}
	deleted := make([]string, 0, len(ids))
	for _, id := range ids {
		if _, skip := seen[id]; !skip {
			seen[id] = struct{}{}
			deleted = append(deleted, id)
		}
	}
	return deleted, nil
}
