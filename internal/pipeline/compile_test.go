package pipeline

import (
	"errors"
	"os"
	"strings"
	"testing"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

func TestCompileKilnPipeline(t *testing.T) {
	src, err := os.ReadFile("../../.kiln/pipeline.yaml")
	if err != nil {
		t.Fatal(err)
	}
	p, chk, err := Compile(".kiln/pipeline.yaml", src)
	if err != nil {
		t.Fatalf("compile: %v", err)
	}
	if got := len(p.Jobs); got != 4 {
		t.Fatalf("jobs = %d, want 4", got)
	}
	var names []string
	for _, v := range p.Vars {
		names = append(names, v.Name)
	}
	// version depends on is_release, so is_release must come first.
	if strings.Join(names, ",") != "is_release,protos_changed,version" {
		t.Errorf("vars order = %v", names)
	}
	if typ := p.Vars[2].Expr.ResultType; typ != "string" {
		t.Errorf("vars.version type = %q, want string", typ)
	}

	vars, err := chk.EvalVars(&kilnv1.Event{Type: "tag", Tag: "v1.2.0", Ref: "refs/tags/v1.2.0", Sha: "abcdef0123"})
	if err != nil {
		t.Fatal(err)
	}
	if got := vars["version"].Value(); got != "1.2.0" {
		t.Errorf("vars.version = %v, want 1.2.0", got)
	}
}

func TestCompileErrors(t *testing.T) {
	tests := []struct {
		name string
		src  string
		want []string // substrings, each must appear in some diagnostic
	}{
		{
			name: "missing required keys",
			src:  "on: [push]\n",
			want: []string{`missing required key "version"`, `missing required key "jobs"`},
		},
		{
			name: "wrong version",
			src:  "version: 2\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n",
			want: []string{"1:10: version: only version 0 is supported"},
		},
		{
			name: "unknown key with suggestion",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    need: [b]\n    steps: [{run: x}]\n",
			want: []string{`5:5: job a: unknown key "need" (did you mean "needs"?)`},
		},
		{
			name: "future key",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    matrix: {go: [1]}\n    steps: [{run: x}]\n",
			want: []string{`job a: "matrix" is not supported in v0 yet`},
		},
		{
			name: "future trigger",
			src:  "version: 0\non:\n  schedule: {}\njobs:\n  a:\n    steps: [{run: x}]\n",
			want: []string{`on: "schedule" is not supported in v0 yet`},
		},
		{
			name: "if must be bool",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    if: event.ref\n    steps: [{run: x}]\n",
			want: []string{`job a: if: must be bool, but "event.ref" is string`},
		},
		{
			name: "undeclared reference points at the column",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    if: event.reff == \"x\"\n    steps: [{run: x}]\n",
			want: []string{"5:14: job a: if:", "reff"},
		},
		{
			name: "unknown var",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    if: vars.nope\n    steps: [{run: x}]\n",
			want: []string{"job a: if: unknown var \"vars.nope\""},
		},
		{
			name: "var cycle",
			src:  "version: 0\non: [push]\nvars:\n  a: vars.b\n  b: vars.a\njobs:\n  x:\n    steps: [{run: x}]\n",
			want: []string{"vars: cycle: a -> b -> a"},
		},
		{
			name: "needs unknown job",
			src:  "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  test:\n    needs: [buld]\n    steps: [{run: x}]\n",
			want: []string{`job test: needs unknown job "buld" (did you mean "build"?)`},
		},
		{
			name: "needs cycle",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    needs: [b]\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    steps: [{run: x}]\n",
			want: []string{"jobs: needs cycle: a -> b -> a"},
		},
		{
			name: "expressions in run are rejected",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: echo ${{ event.sha }}\n",
			want: []string{"run must not contain ${{ }} expressions"},
		},
		{
			name: "unclosed template",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    image: 'golang:${{ event.sha'\n    steps: [{run: x}]\n",
			want: []string{"job a: image: unclosed ${{"},
		},
		{
			name: "template must be printable",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    image: 'x:${{ event.changed_files }}'\n    steps: [{run: x}]\n",
			want: []string{"only strings, numbers and booleans"},
		},
		{
			name: "if does not take ${{ }}",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    if: ${{ true }}\n    steps: [{run: x}]\n",
			want: []string{"write the expression without ${{ }}"},
		},
		{
			name: "step uses is future",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: kiln/setup-go@v1\n",
			want: []string{`step 1: "uses" is not supported in v0 yet`},
		},
		{
			name: "duplicate key",
			src:  "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  a:\n    steps: [{run: y}]\n",
			want: []string{`6:3: invalid YAML: mapping key "a" already defined at [4:3]`},
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			_, _, err := Compile("p.yaml", []byte(tt.src))
			var d *Diagnostics
			if !errors.As(err, &d) {
				t.Fatalf("want diagnostics, got %v", err)
			}
			got := d.Error()
			for _, w := range tt.want {
				if !strings.Contains(got, w) {
					t.Errorf("missing %q in:\n%s", w, got)
				}
			}
		})
	}
}

func TestConditionUnknownJobs(t *testing.T) {
	src := "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    if: jobs.a.result == \"success\"\n    steps: [{run: x}]\n"
	p, chk, err := Compile("p.yaml", []byte(src))
	if err != nil {
		t.Fatal(err)
	}
	cond := p.Jobs[1].Condition
	got, err := chk.Condition(cond, &Context{Event: &kilnv1.Event{}})
	if err != nil || got != Unknown {
		t.Fatalf("without job results: got %v, %v; want Unknown", got, err)
	}
	got, err = chk.Condition(cond, &Context{Event: &kilnv1.Event{}, Jobs: map[string]*kilnv1.JobResult{"a": {Result: "success"}}})
	if err != nil || got != True {
		t.Fatalf("with job results: got %v, %v; want True", got, err)
	}
}
