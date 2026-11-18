// Package pipeline compiles .kiln/pipeline.yaml into the pipeline IR
// (kiln.v1.Pipeline) and type-checks its CEL expressions.
package pipeline

import (
	"regexp"
	"sort"
	"strconv"
	"strings"

	"github.com/goccy/go-yaml/ast"
	"github.com/goccy/go-yaml/parser"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

// Keys accepted in v0, and keys from the design (docs/design/) that v0 rejects
// with a "not supported yet" message instead of "unknown key".
var (
	topKeys       = []string{"version", "on", "vars", "jobs"}
	topFuture     = []string{"inputs", "registries"}
	triggerKeys   = []string{"push", "pull_request"}
	triggerFuture = []string{"schedule", "manual", "api"}
	jobKeys       = []string{"needs", "runs-on", "image", "if", "env", "steps"}
	jobFuture     = []string{
		"matrix", "services", "cache", "docker", "environment", "secrets", "identity",
		"concurrency", "resources", "checkout", "timeout", "uses", "with", "post",
	}
	stepKeys   = []string{"name", "run", "dir", "env", "if", "cache", "outputs"}
	stepFuture = []string{
		"uses", "with", "id", "secrets", "identity", "reports", "annotate", "timeout", "image",
	}
)

var (
	identRE   = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]*$`)
	jobNameRE = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_-]*$`)
)

type compiler struct {
	diags Diagnostics
	// Where each expression came from, for error messages and exact columns.
	exprs map[*kilnv1.Expr]exprInfo
}

type exprInfo struct {
	where string
	node  ast.Node // nil for expressions inside templates
}

// Compile parses and type-checks a pipeline. On success it returns the IR and
// a Checker that can evaluate its expressions. Otherwise it returns every
// problem found.
func Compile(path string, src []byte) (*kilnv1.Pipeline, *Checker, error) {
	c := &compiler{diags: Diagnostics{Path: path}, exprs: map[*kilnv1.Expr]exprInfo{}}
	p := c.parse(src)
	if p == nil || !c.diags.Empty() {
		return nil, nil, &c.diags
	}
	p.SourcePath = path
	chk := newChecker(p, c)
	if !c.diags.Empty() {
		return nil, nil, &c.diags
	}
	return p, chk, nil
}

func (c *compiler) parse(src []byte) *kilnv1.Pipeline {
	file, err := parser.ParseBytes(src, 0)
	if err != nil {
		// goccy errors start with "[line:col] message", followed by a snippet.
		msg := strings.SplitN(err.Error(), "\n", 2)[0]
		var l *kilnv1.Location
		if m := yamlErrRE.FindStringSubmatch(msg); m != nil {
			line, _ := strconv.Atoi(m[1])
			col, _ := strconv.Atoi(m[2])
			l, msg = &kilnv1.Location{Line: uint32(line), Column: uint32(col)}, m[3]
		}
		c.diags.add(l, "invalid YAML: %s", msg)
		return nil
	}
	if len(file.Docs) != 1 || file.Docs[0].Body == nil {
		c.diags.add(nil, "a pipeline file must contain exactly one YAML document")
		return nil
	}
	root := file.Docs[0].Body
	entries := c.mapping(root, "pipeline")
	c.checkKeys(entries, topKeys, topFuture, "pipeline")

	p := &kilnv1.Pipeline{}
	var haveVersion, haveJobs bool
	for _, e := range entries {
		switch e.key {
		case "version":
			haveVersion = true
			if s, ok := c.scalar(e.value, "version"); ok && s != "0" {
				c.diags.add(loc(e.value), "version: only version 0 is supported, got %q", s)
			}
		case "on":
			p.Triggers = c.triggers(e)
		case "vars":
			p.Vars = c.vars(e)
		case "jobs":
			haveJobs = true
			p.Jobs = c.jobs(e)
		}
	}
	if !haveVersion {
		c.diags.add(loc(root), "pipeline: missing required key \"version\"")
	}
	if !haveJobs {
		c.diags.add(loc(root), "pipeline: missing required key \"jobs\"")
	}
	if p.Triggers == nil {
		c.diags.add(loc(root), "pipeline: missing required key \"on\"")
	}
	c.checkNeeds(p.Jobs)
	return p
}

// triggers accepts `on: [push, pull_request]` or a mapping with filters.
func (c *compiler) triggers(e entry) *kilnv1.Triggers {
	t := &kilnv1.Triggers{}
	if seq, ok := unwrap(e.value).(*ast.SequenceNode); ok {
		for _, item := range seq.Values {
			name, ok := c.scalar(item, "on item")
			if !ok {
				continue
			}
			c.checkKeys([]entry{{key: name, keyLoc: loc(item)}}, triggerKeys, triggerFuture, "on")
			c.setTrigger(t, name, nil)
		}
		return t
	}
	entries := c.mapping(e.value, "on")
	c.checkKeys(entries, triggerKeys, triggerFuture, "on")
	for _, te := range entries {
		c.setTrigger(t, te.key, te.value)
	}
	return t
}

func (c *compiler) setTrigger(t *kilnv1.Triggers, name string, filters ast.Node) {
	switch name {
	case "push":
		t.Push = &kilnv1.PushTrigger{}
		entries := c.mapping(filters, "on.push")
		c.checkKeys(entries, []string{"branches", "tags"}, []string{"paths", "paths-ignore"}, "on.push")
		for _, e := range entries {
			switch e.key {
			case "branches":
				t.Push.Branches = c.stringList(e.value, "on.push.branches")
			case "tags":
				t.Push.Tags = c.stringList(e.value, "on.push.tags")
			}
		}
	case "pull_request":
		t.PullRequest = &kilnv1.PullRequestTrigger{}
		entries := c.mapping(filters, "on.pull_request")
		c.checkKeys(entries, []string{"branches"}, []string{"paths", "paths-ignore", "types"}, "on.pull_request")
		for _, e := range entries {
			if e.key == "branches" {
				t.PullRequest.Branches = c.stringList(e.value, "on.pull_request.branches")
			}
		}
	}
}

var (
	varRefRE  = regexp.MustCompile(`\bvars\.([A-Za-z_][A-Za-z0-9_]*)`)
	yamlErrRE = regexp.MustCompile(`^\[(\d+):(\d+)\] (.*)$`)
)

// vars returns the vars in dependency order. A var may reference earlier vars
// as vars.<name>; cycles are errors.
func (c *compiler) vars(e entry) []*kilnv1.Var {
	byName := map[string]*kilnv1.Var{}
	var names []string
	for _, ve := range c.mapping(e.value, "vars") {
		if !identRE.MatchString(ve.key) {
			c.diags.add(ve.keyLoc, "vars: %q is not a valid name (letters, digits, _)", ve.key)
			continue
		}
		x := c.expr(ve.value, "vars."+ve.key)
		if x == nil {
			continue
		}
		byName[ve.key] = &kilnv1.Var{Name: ve.key, Expr: x}
		names = append(names, ve.key)
	}
	sort.Strings(names)

	deps := map[string][]string{}
	for _, n := range names {
		for _, m := range varRefRE.FindAllStringSubmatch(byName[n].Expr.Source, -1) {
			if _, ok := byName[m[1]]; ok {
				deps[n] = append(deps[n], m[1])
			}
		}
	}
	order, cycle := topoSort(names, deps)
	if cycle != nil {
		v := byName[cycle[0]]
		c.diags.add(v.Expr.Location, "vars: cycle: %s", strings.Join(append(cycle, cycle[0]), " -> "))
	}
	out := make([]*kilnv1.Var, 0, len(order))
	for _, n := range order {
		out = append(out, byName[n])
	}
	return out
}

func (c *compiler) jobs(e entry) []*kilnv1.Job {
	entries := c.mapping(e.value, "jobs")
	if len(entries) == 0 {
		c.diags.add(e.keyLoc, "jobs: at least one job is required")
	}
	var jobs []*kilnv1.Job
	for _, je := range entries {
		if !jobNameRE.MatchString(je.key) {
			c.diags.add(je.keyLoc, "jobs: %q is not a valid job name (letters, digits, _ and -)", je.key)
			continue
		}
		jobs = append(jobs, c.job(je))
	}
	sort.Slice(jobs, func(i, j int) bool { return jobs[i].Name < jobs[j].Name })
	return jobs
}

func (c *compiler) job(e entry) *kilnv1.Job {
	where := "job " + e.key
	j := &kilnv1.Job{Name: e.key, Location: e.keyLoc}
	entries := c.mapping(e.value, where)
	c.checkKeys(entries, jobKeys, jobFuture, where)
	haveSteps := false
	for _, f := range entries {
		switch f.key {
		case "needs":
			j.Needs = c.stringList(f.value, where+": needs")
		case "runs-on":
			j.RunsOn = c.stringList(f.value, where+": runs-on")
		case "image":
			j.Image = c.template(f.value, where+": image")
		case "if":
			j.Condition = c.expr(f.value, where+": if")
		case "env":
			j.Env = c.env(f.value, where+": env")
		case "steps":
			haveSteps = true
			seq, ok := unwrap(f.value).(*ast.SequenceNode)
			if !ok || len(seq.Values) == 0 {
				c.diags.add(loc(f.value), "%s: steps must be a non-empty list", where)
				continue
			}
			for i, s := range seq.Values {
				j.Steps = append(j.Steps, c.step(s, where, i+1))
			}
		}
	}
	if !haveSteps {
		c.diags.add(e.keyLoc, "%s: missing required key \"steps\"", where)
	}
	return j
}

func (c *compiler) step(n ast.Node, job string, index int) *kilnv1.Step {
	where := job + ": step " + strconv.Itoa(index)
	s := &kilnv1.Step{Location: loc(n)}
	entries := c.mapping(n, where)
	c.checkKeys(entries, stepKeys, stepFuture, where)
	haveRun := false
	for _, f := range entries {
		switch f.key {
		case "name":
			s.Name, _ = c.scalar(f.value, where+": name")
		case "run":
			haveRun = true
			s.Run, _ = c.scalar(f.value, where+": run")
			if strings.Contains(s.Run, "${{") {
				c.diags.add(loc(f.value), "%s: run must not contain ${{ }} expressions; pass values through env and read them as $VARS (ADR-0002)", where)
			}
		case "dir":
			s.Dir, _ = c.scalar(f.value, where+": dir")
		case "env":
			s.Env = c.env(f.value, where+": env")
		case "if":
			s.Condition = c.expr(f.value, where+": if")
		case "cache":
			ce := c.mapping(f.value, where+": cache")
			c.checkKeys(ce, []string{"inputs"}, nil, where+": cache")
			s.Cache = &kilnv1.StepCache{}
			for _, x := range ce {
				s.Cache.Inputs = c.stringList(x.value, where+": cache.inputs")
			}
			if len(s.Cache.Inputs) == 0 {
				c.diags.add(loc(f.value), "%s: cache needs at least one entry in inputs", where)
			}
		case "outputs":
			s.Outputs = c.stringList(f.value, where+": outputs")
		}
	}
	if !haveRun && !hasKey(entries, "uses") {
		c.diags.add(loc(n), "%s: missing required key \"run\"", where)
	}
	if s.Name == "" {
		s.Name = firstLine(s.Run, 60)
	}
	return s
}

func (c *compiler) env(n ast.Node, where string) map[string]*kilnv1.Template {
	out := map[string]*kilnv1.Template{}
	for _, e := range c.mapping(n, where) {
		if !identRE.MatchString(e.key) {
			c.diags.add(e.keyLoc, "%s: %q is not a valid variable name", where, e.key)
			continue
		}
		if t := c.template(e.value, where+"."+e.key); t != nil {
			out[e.key] = t
		}
	}
	return out
}

// expr records a CEL expression. `if: false` and similar scalars are accepted.
func (c *compiler) expr(n ast.Node, where string) *kilnv1.Expr {
	s, ok := c.scalar(n, where)
	if !ok {
		return nil
	}
	s = strings.TrimSpace(s)
	if strings.HasPrefix(s, "${{") {
		c.diags.add(loc(n), "%s: write the expression without ${{ }}; this field is always CEL", where)
		return nil
	}
	x := &kilnv1.Expr{Source: s, Location: loc(n)}
	c.exprs[x] = exprInfo{where: where, node: n}
	return x
}

// template splits a string into literal parts and ${{ expr }} parts.
func (c *compiler) template(n ast.Node, where string) *kilnv1.Template {
	s, ok := c.scalar(n, where)
	if !ok {
		return nil
	}
	t := &kilnv1.Template{Location: loc(n)}
	rest := s
	for {
		i := strings.Index(rest, "${{")
		if i < 0 {
			if rest != "" {
				t.Parts = append(t.Parts, &kilnv1.TemplatePart{Part: &kilnv1.TemplatePart_Literal{Literal: rest}})
			}
			return t
		}
		if i > 0 {
			t.Parts = append(t.Parts, &kilnv1.TemplatePart{Part: &kilnv1.TemplatePart_Literal{Literal: rest[:i]}})
		}
		end := strings.Index(rest[i:], "}}")
		if end < 0 {
			c.diags.add(loc(n), "%s: unclosed ${{", where)
			return nil
		}
		src := strings.TrimSpace(rest[i+3 : i+end])
		if src == "" {
			c.diags.add(loc(n), "%s: empty ${{ }}", where)
			return nil
		}
		x := &kilnv1.Expr{Source: src, Location: loc(n)}
		c.exprs[x] = exprInfo{where: where}
		t.Parts = append(t.Parts, &kilnv1.TemplatePart{Part: &kilnv1.TemplatePart_Expr{Expr: x}})
		rest = rest[i+end+2:]
	}
}

// checkNeeds reports unknown jobs and cycles in needs.
func (c *compiler) checkNeeds(jobs []*kilnv1.Job) {
	byName := map[string]*kilnv1.Job{}
	var names []string
	for _, j := range jobs {
		byName[j.Name] = j
		names = append(names, j.Name)
	}
	deps := map[string][]string{}
	for _, j := range jobs {
		for _, n := range j.Needs {
			switch {
			case n == j.Name:
				c.diags.add(j.Location, "job %s: needs itself", j.Name)
			case byName[n] == nil:
				msg := "job " + j.Name + ": needs unknown job \"" + n + "\""
				if s := closest(n, names); s != "" {
					msg += " (did you mean \"" + s + "\"?)"
				}
				c.diags.add(j.Location, "%s", msg)
			default:
				deps[j.Name] = append(deps[j.Name], n)
			}
		}
	}
	if _, cycle := topoSort(names, deps); cycle != nil {
		c.diags.add(byName[cycle[0]].Location, "jobs: needs cycle: %s", strings.Join(append(cycle, cycle[0]), " -> "))
	}
}

// topoSort orders names so dependencies come first, breaking ties by name.
// It returns a cycle if there is one.
func topoSort(names []string, deps map[string][]string) (order, cycle []string) {
	const (
		unvisited = iota
		visiting
		done
	)
	state := map[string]int{}
	var stack []string
	var visit func(string) bool
	visit = func(n string) bool {
		switch state[n] {
		case done:
			return true
		case visiting:
			for i, s := range stack {
				if s == n {
					cycle = append([]string(nil), stack[i:]...)
				}
			}
			return false
		}
		state[n] = visiting
		stack = append(stack, n)
		ds := append([]string(nil), deps[n]...)
		sort.Strings(ds)
		for _, d := range ds {
			if !visit(d) {
				return false
			}
		}
		stack = stack[:len(stack)-1]
		state[n] = done
		order = append(order, n)
		return true
	}
	sorted := append([]string(nil), names...)
	sort.Strings(sorted)
	for _, n := range sorted {
		if !visit(n) {
			return nil, cycle
		}
	}
	return order, nil
}

func hasKey(entries []entry, key string) bool {
	for _, e := range entries {
		if e.key == key {
			return true
		}
	}
	return false
}

func firstLine(s string, max int) string {
	s = strings.TrimSpace(s)
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		s = s[:i] + " …"
	}
	if len(s) > max {
		s = s[:max] + "…"
	}
	return s
}

