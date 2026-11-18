// Package plan works out what a pipeline would do for an event, without
// running anything. It powers `kiln plan`.
package plan

import (
	"fmt"
	"io"
	"path"
	"sort"
	"strings"

	"cel.dev/cel-go/common/types/ref"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
	"github.com/itayporezky/kiln/internal/pipeline"
)

// Status is what would happen to a job or step.
type Status int

// Possible statuses.
const (
	Run     Status = iota // would run
	Skip                  // would be skipped
	Runtime               // depends on results only known while running
)

// Result is the plan for one event.
type Result struct {
	Event         *kilnv1.Event
	Triggered     bool
	TriggerReason string
	Vars          []VarValue
	Jobs          []*JobPlan
}

// VarValue is an evaluated var.
type VarValue struct {
	Name  string
	Value string
}

// JobPlan is the plan for one job.
type JobPlan struct {
	Name   string
	Needs  []string
	Status Status
	Reason string
	Image  string
	Steps  []*StepPlan
}

// StepPlan is the plan for one step.
type StepPlan struct {
	Name   string
	Status Status
	Reason string
	Cached bool // has a step cache; may be skipped on a cache hit
}

// Make plans the pipeline for an event.
func Make(p *kilnv1.Pipeline, chk *pipeline.Checker, ev *kilnv1.Event) (*Result, error) {
	r := &Result{Event: ev}
	r.Triggered, r.TriggerReason = matchTrigger(p.Triggers, ev)
	if !r.Triggered {
		return r, nil
	}
	vars, err := chk.EvalVars(ev)
	if err != nil {
		return nil, err
	}
	for _, v := range p.Vars {
		r.Vars = append(r.Vars, VarValue{Name: v.Name, Value: show(vars[v.Name])})
	}
	ctx := &pipeline.Context{Event: ev, Vars: vars} // Jobs nil: results unknown

	byName := map[string]*JobPlan{}
	for _, j := range order(p.Jobs) {
		jp := &JobPlan{Name: j.Name, Needs: j.Needs}
		byName[j.Name] = jp
		r.Jobs = append(r.Jobs, jp)

		jp.Status, jp.Reason = Run, ""
		for _, n := range j.Needs {
			dep := byName[n]
			if dep.Status == Skip {
				jp.Status, jp.Reason = Skip, "needs "+n+", which is skipped"
				break
			}
			if dep.Status == Runtime && jp.Status == Run {
				jp.Status, jp.Reason = Runtime, "runs only if "+n+" runs"
			}
		}
		if jp.Status == Skip {
			continue
		}
		switch tri, err := chk.Condition(j.Condition, ctx); {
		case err != nil:
			return nil, fmt.Errorf("job %s: if: %w", j.Name, err)
		case tri == pipeline.False:
			jp.Status, jp.Reason = Skip, fmt.Sprintf("if: %s is false", j.Condition.Source)
			continue
		case tri == pipeline.Unknown:
			jp.Status, jp.Reason = Runtime, fmt.Sprintf("if: %s depends on job results", j.Condition.Source)
		}
		if img, _, err := chk.Template(j.Image, ctx); err != nil {
			return nil, fmt.Errorf("job %s: image: %w", j.Name, err)
		} else {
			jp.Image = img
		}
		for _, s := range j.Steps {
			sp := &StepPlan{Name: s.Name, Status: Run, Cached: s.Cache != nil}
			switch tri, err := chk.Condition(s.Condition, ctx); {
			case err != nil:
				return nil, fmt.Errorf("job %s: step %q: if: %w", j.Name, s.Name, err)
			case tri == pipeline.False:
				sp.Status, sp.Reason = Skip, fmt.Sprintf("if: %s is false", s.Condition.Source)
			case tri == pipeline.Unknown:
				sp.Status, sp.Reason = Runtime, fmt.Sprintf("if: %s depends on job results", s.Condition.Source)
			}
			jp.Steps = append(jp.Steps, sp)
		}
	}
	return r, nil
}

// matchTrigger decides whether the pipeline's triggers fire for an event.
// Globs use path.Match: "*" matches within one path segment ("release/*").
func matchTrigger(t *kilnv1.Triggers, ev *kilnv1.Event) (bool, string) {
	switch ev.GetType() {
	case "push":
		pt := t.GetPush()
		switch {
		case pt == nil:
			return false, "on.push is not set"
		case len(pt.Branches) == 0 && len(pt.Tags) == 0:
			return true, "on.push has no filters"
		case len(pt.Branches) == 0:
			return false, "on.push only lists tags"
		}
		return globs(pt.Branches, ev.GetBranch(), "on.push.branches")
	case "tag":
		pt := t.GetPush()
		switch {
		case pt == nil:
			return false, "on.push is not set"
		case len(pt.Branches) == 0 && len(pt.Tags) == 0:
			return true, "on.push has no filters"
		case len(pt.Tags) == 0:
			return false, "on.push only lists branches"
		}
		return globs(pt.Tags, ev.GetTag(), "on.push.tags")
	case "pull_request":
		pr := t.GetPullRequest()
		switch {
		case pr == nil:
			return false, "on.pull_request is not set"
		case len(pr.Branches) == 0:
			return true, "on.pull_request has no filters"
		}
		return globs(pr.Branches, ev.GetPullRequest().GetBaseBranch(), "on.pull_request.branches")
	}
	return false, fmt.Sprintf("event type %q has no trigger", ev.GetType())
}

func globs(patterns []string, name, field string) (bool, string) {
	for _, p := range patterns {
		if ok, _ := path.Match(p, name); ok {
			return true, fmt.Sprintf("%s matches %q", field, p)
		}
	}
	return false, fmt.Sprintf("%q matches none of %s %v", name, field, patterns)
}

// order sorts jobs so needed jobs come first, ties broken by name.
func order(jobs []*kilnv1.Job) []*kilnv1.Job {
	done := map[string]bool{}
	var out []*kilnv1.Job
	remaining := append([]*kilnv1.Job(nil), jobs...)
	sort.Slice(remaining, func(i, k int) bool { return remaining[i].Name < remaining[k].Name })
	for len(remaining) > 0 {
		var next []*kilnv1.Job
		for _, j := range remaining {
			ready := true
			for _, n := range j.Needs {
				if !done[n] {
					ready = false
				}
			}
			if ready {
				out = append(out, j)
				done[j.Name] = true
			} else {
				next = append(next, j)
			}
		}
		if len(next) == len(remaining) { // cycle; the compiler rejects these
			return append(out, next...)
		}
		remaining = next
	}
	return out
}

func show(v ref.Val) string {
	if s, ok := v.Value().(string); ok {
		return fmt.Sprintf("%q", s)
	}
	return fmt.Sprint(v.Value())
}

// Write prints the plan for people.
func (r *Result) Write(w io.Writer) {
	ev := r.Event
	sha := ev.GetSha()
	if len(sha) > 7 {
		sha = sha[:7]
	}
	fmt.Fprintf(w, "event:   %s %s %s\n", ev.GetType(), ev.GetRef(), sha)
	if !r.Triggered {
		fmt.Fprintf(w, "trigger: not triggered (%s)\n", r.TriggerReason)
		return
	}
	fmt.Fprintf(w, "trigger: %s\n", r.TriggerReason)
	if len(r.Vars) > 0 {
		fmt.Fprintln(w, "\nvars:")
		width := 0
		for _, v := range r.Vars {
			width = max(width, len(v.Name))
		}
		for _, v := range r.Vars {
			fmt.Fprintf(w, "  %-*s = %s\n", width, v.Name, v.Value)
		}
	}
	fmt.Fprintln(w, "\njobs:")
	width := 0
	for _, j := range r.Jobs {
		width = max(width, len(j.Name))
	}
	for _, j := range r.Jobs {
		line := fmt.Sprintf("  %s %-*s", mark(j.Status), width, j.Name)
		var notes []string
		if len(j.Needs) > 0 {
			notes = append(notes, "needs "+strings.Join(j.Needs, ", "))
		}
		if j.Image != "" {
			notes = append(notes, "image "+j.Image)
		}
		if j.Reason != "" {
			notes = append(notes, j.Reason)
		}
		if len(notes) > 0 {
			line += "  " + strings.Join(notes, "; ")
		}
		fmt.Fprintln(w, strings.TrimRight(line, " "))
		for _, s := range j.Steps {
			sl := fmt.Sprintf("      %s %s", mark(s.Status), s.Name)
			if s.Cached {
				sl += "  (cached by inputs)"
			}
			if s.Reason != "" {
				sl += "  " + s.Reason
			}
			fmt.Fprintln(w, sl)
		}
	}
}

func mark(s Status) string {
	switch s {
	case Skip:
		return "✗"
	case Runtime:
		return "?"
	}
	return "✓"
}
