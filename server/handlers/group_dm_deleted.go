package handlers

import (
	"net/http"

	"github.com/argeinfina/hichat/pkg"
)

// Deleted answers which of the caller's cached group ids no longer exist. It
// changes nothing and runs in the background, so it does not spend the
// caller's group-changes allowance.
func (h *GroupDMHandler) Deleted(w http.ResponseWriter, r *http.Request) {
	u, ok := groupDMUser(r)
	if !ok {
		pkg.Error(w, pkg.ErrUnauthorized)
		return
	}
	if !groupDMAccountMatches(w, r, u) {
		return
	}
	var req struct {
		GroupIDs []string `json:"group_ids"`
	}
	if !decodeGroupJSON(w, r, &req) {
		return
	}
	deleted, err := h.service.DeletedGroups(r.Context(), req.GroupIDs)
	if err != nil {
		pkg.ErrorCtxErr(r.Context(), w, err)
		return
	}
	pkg.JSON(w, http.StatusOK, map[string]any{"deleted_group_ids": deleted})
}

// DeletedMessages is Deleted for the caller's cached 1:1 and group messages.
func (h *GroupDMHandler) DeletedMessages(w http.ResponseWriter, r *http.Request) {
	u, ok := groupDMUser(r)
	if !ok {
		pkg.Error(w, pkg.ErrUnauthorized)
		return
	}
	if !groupDMAccountMatches(w, r, u) {
		return
	}
	var req struct {
		MessageIDs []string `json:"message_ids"`
	}
	if !decodeGroupJSON(w, r, &req) {
		return
	}
	deleted, err := h.service.DeletedMessages(r.Context(), req.MessageIDs)
	if err != nil {
		pkg.ErrorCtxErr(r.Context(), w, err)
		return
	}
	pkg.JSON(w, http.StatusOK, map[string]any{"deleted_message_ids": deleted})
}
