package services

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/argeinfina/hichat/pkg"
	"github.com/argeinfina/hichat/repository"
)

type groupExistenceRepo struct {
	repository.GroupDMRepository
	existing []string
	err      error
	calls    int
}

func (r *groupExistenceRepo) FilterExisting(context.Context, []string) ([]string, error) {
	r.calls++
	return r.existing, r.err
}

func TestDeletedGroupsAnswersEachMissingIDOnceInOrder(t *testing.T) {
	service := &groupDMService{groups: &groupExistenceRepo{existing: []string{"alive"}}}
	got, err := service.DeletedGroups(context.Background(), []string{"z", "alive", "a", "z"})
	if err != nil || !slices.Equal(got, []string{"z", "a"}) {
		t.Fatalf("deleted=%v err=%v", got, err)
	}
	if got, err := service.DeletedGroups(context.Background(), nil); err != nil || got == nil || len(got) != 0 {
		t.Fatalf("empty lookup=%v err=%v", got, err)
	}
}

func TestDeletedGroupsNeverGuesses(t *testing.T) {
	failure := errors.New("database is away")
	repo := &groupExistenceRepo{err: failure}
	service := &groupDMService{groups: repo}
	if got, err := service.DeletedGroups(context.Background(), []string{"a"}); !errors.Is(err, failure) || got != nil {
		t.Fatalf("a failed lookup answered %v err=%v", got, err)
	}
	repo.calls = 0
	for _, ids := range [][]string{{""}, {"ok", "a b"}, {"a\x00"}, {strings.Repeat("x", 129)}, slices.Repeat([]string{"a"}, MaxDeletedGroupLookup+1)} {
		if _, err := service.DeletedGroups(context.Background(), ids); !errors.Is(err, pkg.ErrBadRequest) {
			t.Fatalf("%.40q: err=%v", ids, err)
		}
	}
	if repo.calls != 0 {
		t.Fatalf("refused lookups reached the database %d times", repo.calls)
	}
}

func (r *groupExistenceRepo) FilterExistingMessages(context.Context, []string) ([]string, error) {
	r.calls++
	return r.existing, r.err
}

func TestDeletedMessagesNeverGuesses(t *testing.T) {
	repo := &groupExistenceRepo{existing: []string{"alive"}}
	service := &groupDMService{groups: repo}
	if got, err := service.DeletedMessages(context.Background(), []string{"z", "alive", "a", "z"}); err != nil || !slices.Equal(got, []string{"z", "a"}) {
		t.Fatalf("deleted=%v err=%v", got, err)
	}
	if _, err := service.DeletedMessages(context.Background(), slices.Repeat([]string{"a"}, MaxDeletedMessageLookup)); err != nil {
		t.Fatal(err)
	}
	repo.calls = 0
	for _, ids := range [][]string{{""}, {"ok", "a b"}, slices.Repeat([]string{"a"}, MaxDeletedMessageLookup+1)} {
		if _, err := service.DeletedMessages(context.Background(), ids); !errors.Is(err, pkg.ErrBadRequest) {
			t.Fatalf("%.40q: err=%v", ids, err)
		}
	}
	if repo.calls != 0 {
		t.Fatalf("refused lookups reached the database %d times", repo.calls)
	}
	repo.err = errors.New("database is away")
	if got, err := service.DeletedMessages(context.Background(), []string{"a"}); !errors.Is(err, repo.err) || got != nil {
		t.Fatalf("a failed lookup answered %v err=%v", got, err)
	}
}
