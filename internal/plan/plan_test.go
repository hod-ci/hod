package plan

import (
	"os"
	"strings"
	"testing"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
	"github.com/itayporezky/kiln/internal/pipeline"
)

func compileKiln(t *testing.T) (*kilnv1.Pipeline, *pipeline.Checker) {
	t.Helper()
	src, err := os.ReadFile("../../.kiln/pipeline.yaml")
	if err != nil {
		t.Fatal(err)
	}
	p, chk, err := pipeline.Compile(".kiln/pipeline.yaml", src)
	if err != nil {
		t.Fatal(err)
	}
	return p, chk
}

func statuses(r *Result) map[string]Status {
	m := map[string]Status{}
	for _, j := range r.Jobs {
		m[j.Name] = j.Status
		for _, s := range j.Steps {
			m[j.Name+"/"+s.Name] = s.Status
		}
	}
	return m
}

func TestPlanKilnPipeline(t *testing.T) {
	p, chk := compileKiln(t)
	tests := []struct {
		name      string
		ev        *kilnv1.Event
		triggered bool
		want      map[string]Status
	}{
		{
			name:      "push to master",
			ev:        &kilnv1.Event{Type: "push", Branch: "master", Ref: "refs/heads/master", Sha: "abcdef0123"},
			triggered: true,
			want:      map[string]Status{"lint": Run, "lint/buf breaking": Skip, "test": Run, "build": Run, "release": Skip},
		},
		{
			name:      "push to other branch",
			ev:        &kilnv1.Event{Type: "push", Branch: "feature", Ref: "refs/heads/feature", Sha: "abcdef0123"},
			triggered: false,
		},
		{
			name: "pull request changing protos",
			ev: &kilnv1.Event{
				Type: "pull_request", Ref: "refs/pull/7/head", Sha: "abcdef0123",
				ChangedFiles: []string{"proto/kiln/v1/event.proto"},
				PullRequest:  &kilnv1.PullRequest{Number: 7, BaseBranch: "master"},
			},
			triggered: true,
			want:      map[string]Status{"lint/buf breaking": Run, "release": Skip},
		},
		{
			name:      "release tag",
			ev:        &kilnv1.Event{Type: "tag", Tag: "v1.0.0", Ref: "refs/tags/v1.0.0", Sha: "abcdef0123"},
			triggered: true,
			want:      map[string]Status{"build": Run, "release": Runtime},
		},
		{
			name:      "tag not matching",
			ev:        &kilnv1.Event{Type: "tag", Tag: "nightly", Ref: "refs/tags/nightly", Sha: "abcdef0123"},
			triggered: false,
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			r, err := Make(p, chk, tt.ev)
			if err != nil {
				t.Fatal(err)
			}
			if r.Triggered != tt.triggered {
				t.Fatalf("triggered = %v (%s), want %v", r.Triggered, r.TriggerReason, tt.triggered)
			}
			got := statuses(r)
			for k, want := range tt.want {
				if got[k] != want {
					t.Errorf("%s = %v, want %v", k, got[k], want)
				}
			}
		})
	}
}

func TestSkipPropagatesThroughNeeds(t *testing.T) {
	src := `version: 0
on: [push]
jobs:
  a:
    if: "false"
    steps: [{run: x}]
  b:
    needs: [a]
    steps: [{run: x}]
`
	p, chk, err := pipeline.Compile("p.yaml", []byte(src))
	if err != nil {
		t.Fatal(err)
	}
	r, err := Make(p, chk, &kilnv1.Event{Type: "push", Branch: "main"})
	if err != nil {
		t.Fatal(err)
	}
	var b strings.Builder
	r.Write(&b)
	if !strings.Contains(b.String(), "✗ b  needs a; needs a, which is skipped") {
		t.Errorf("unexpected plan:\n%s", b.String())
	}
}
