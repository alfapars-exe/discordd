package handlers

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/pkg/ratelimit"
	"github.com/argeinfina/hichat/services"
)

type deletedGroupsService struct {
	services.GroupDMService
	asked [][]string
	err   error
}

func (s *deletedGroupsService) DeletedGroups(_ context.Context, ids []string) ([]string, error) {
	s.asked = append(s.asked, ids)
	if s.err != nil {
		return nil, s.err
	}
	return []string{"gone"}, nil
}

func TestDeletedGroupsHTTP(t *testing.T) {
	stub := &deletedGroupsService{}
	limiter := ratelimit.NewMessageRateLimiter(1, time.Minute, time.Minute)
	handler := &GroupDMHandler{service: stub, actionLimiter: limiter}
	call := func(query, body string) *httptest.ResponseRecorder {
		request := httptest.NewRequest(http.MethodPost, "/api/group-dms/deleted"+query, strings.NewReader(body))
		request = request.WithContext(context.WithValue(request.Context(), UserContextKey, &models.User{ID: "reader"}))
		response := httptest.NewRecorder()
		handler.Deleted(response, request)
		return response
	}
	// More calls than the group-changes allowance: a lookup does not use it.
	for range 3 {
		response := call("?expected_user_id=reader", `{"group_ids":["gone","alive"]}`)
		if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"deleted_group_ids":["gone"]`) {
			t.Fatalf("status=%d body=%s", response.Code, response.Body)
		}
	}
	if len(stub.asked) != 3 || !slices.Equal(stub.asked[0], []string{"gone", "alive"}) || !limiter.Allow("reader") {
		t.Fatalf("asked=%v", stub.asked)
	}
	for _, body := range []string{``, `[]`, `{"group_ids":"gone"}`, `{"group_ids":[1]}`, `{"group_ids":[],"x":1}`, `{"group_ids":[]} {}`} {
		if response := call("", body); response.Code != http.StatusBadRequest {
			t.Fatalf("body=%s status=%d", body, response.Code)
		}
	}
	if response := call("?expected_user_id=other", `{"group_ids":["gone"]}`); response.Code != http.StatusConflict {
		t.Fatalf("account mismatch status=%d", response.Code)
	}
	if len(stub.asked) != 3 {
		t.Fatalf("a refused request was looked up: %v", stub.asked)
	}
	stub.err = errors.New("database is away")
	if response := call("", `{"group_ids":["gone"]}`); response.Code != http.StatusInternalServerError || strings.Contains(response.Body.String(), "gone") {
		t.Fatalf("status=%d body=%s", response.Code, response.Body)
	}
}

func (s *deletedGroupsService) DeletedMessages(ctx context.Context, ids []string) ([]string, error) {
	return s.DeletedGroups(ctx, ids)
}

func TestDeletedMessagesHTTP(t *testing.T) {
	stub := &deletedGroupsService{}
	handler := &GroupDMHandler{service: stub}
	for _, tc := range []struct {
		query, body, contains string
		status, asked         int
	}{
		{"?expected_user_id=reader", `{"message_ids":["gone","alive"]}`, `"deleted_message_ids":["gone"]`, http.StatusOK, 1},
		{"?expected_user_id=other", `{"message_ids":["gone"]}`, "GROUP_ACCOUNT_MISMATCH", http.StatusConflict, 0},
		{"", `{"group_ids":["gone"]}`, "invalid request body", http.StatusBadRequest, 0},
		{"", `{"message_ids":"gone"}`, "invalid request body", http.StatusBadRequest, 0},
	} {
		stub.asked = nil
		request := httptest.NewRequest(http.MethodPost, "/api/dms/messages/deleted"+tc.query, strings.NewReader(tc.body))
		request = request.WithContext(context.WithValue(request.Context(), UserContextKey, &models.User{ID: "reader"}))
		response := httptest.NewRecorder()
		handler.DeletedMessages(response, request)
		if response.Code != tc.status || !strings.Contains(response.Body.String(), tc.contains) || len(stub.asked) != tc.asked {
			t.Fatalf("%s: status=%d body=%s asked=%v", tc.body, response.Code, response.Body, stub.asked)
		}
	}
}
