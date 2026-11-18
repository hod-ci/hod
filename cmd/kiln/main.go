// Command kiln is the Kiln CLI.
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"

	"google.golang.org/protobuf/encoding/protojson"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
	"github.com/itayporezky/kiln/internal/pipeline"
	"github.com/itayporezky/kiln/internal/plan"
)

var version = "dev"

const usage = `usage: kiln <command> [flags]

commands:
  plan      show what a pipeline would do for an event, without running it
  validate  compile a pipeline and report problems
  version   print the version

run "kiln <command> -h" for flags.
`

func main() {
	if len(os.Args) < 2 {
		fmt.Fprint(os.Stderr, usage)
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "plan":
		err = runPlan(os.Args[2:], os.Stdout)
	case "validate":
		err = runValidate(os.Args[2:], os.Stdout)
	case "version":
		fmt.Println("kiln", version)
	case "-h", "--help", "help":
		fmt.Print(usage)
	default:
		fmt.Fprintf(os.Stderr, "kiln: unknown command %q\n\n%s", os.Args[1], usage)
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func compileFile(path string) (*kilnv1.Pipeline, *pipeline.Checker, error) {
	src, err := os.ReadFile(path)
	if err != nil {
		return nil, nil, err
	}
	return pipeline.Compile(path, src)
}

func runValidate(args []string, out io.Writer) error {
	fs := flag.NewFlagSet("validate", flag.ExitOnError)
	file := fs.String("f", ".kiln/pipeline.yaml", "pipeline file")
	_ = fs.Parse(args)
	p, _, err := compileFile(*file)
	if err != nil {
		return err
	}
	fmt.Fprintf(out, "%s: ok (%d jobs)\n", *file, len(p.Jobs))
	return nil
}

func runPlan(args []string, out io.Writer) error {
	fs := flag.NewFlagSet("plan", flag.ExitOnError)
	file := fs.String("f", ".kiln/pipeline.yaml", "pipeline file")
	eventFile := fs.String("event-file", "", "JSON file with a kiln.v1.Event (overrides the flags below)")
	typ := fs.String("event", "push", "event type: push, pull_request or tag")
	ref := fs.String("ref", "", "branch or tag name, or a full ref (default: current git branch)")
	base := fs.String("base", "main", "pull_request: base branch")
	changed := fs.String("changed", "", "comma-separated changed files (default: none)")
	fork := fs.Bool("from-fork", false, "pull_request: head branch is in a fork")
	_ = fs.Parse(args)

	p, chk, err := compileFile(*file)
	if err != nil {
		return err
	}
	var ev *kilnv1.Event
	if *eventFile != "" {
		data, err := os.ReadFile(*eventFile)
		if err != nil {
			return err
		}
		ev = &kilnv1.Event{}
		if err := protojson.Unmarshal(data, ev); err != nil {
			return fmt.Errorf("%s: %w", *eventFile, err)
		}
	} else {
		ev, err = eventFromFlags(*typ, *ref, *base, *changed, *fork)
		if err != nil {
			return err
		}
	}
	r, err := plan.Make(p, chk, ev)
	if err != nil {
		return err
	}
	r.Write(out)
	return nil
}

// eventFromFlags builds an event from flags and local git state.
func eventFromFlags(typ, ref, base, changed string, fork bool) (*kilnv1.Event, error) {
	ev := &kilnv1.Event{Type: typ, Sha: git("rev-parse", "HEAD"), Actor: &kilnv1.Actor{Login: git("config", "user.name")}}
	if ev.Sha == "" {
		ev.Sha = strings.Repeat("0", 40)
	}
	if changed != "" {
		ev.ChangedFiles = strings.Split(changed, ",")
	}
	if ref == "" && typ != "tag" {
		ref = git("rev-parse", "--abbrev-ref", "HEAD")
	}
	name := strings.TrimPrefix(strings.TrimPrefix(ref, "refs/heads/"), "refs/tags/")
	switch typ {
	case "push":
		ev.Branch, ev.Ref = name, "refs/heads/"+name
	case "tag":
		if name == "" {
			return nil, errors.New("plan: --event tag needs --ref <tag>")
		}
		ev.Tag, ev.Ref = name, "refs/tags/"+name
	case "pull_request":
		ev.Ref = "refs/pull/1/head"
		ev.PullRequest = &kilnv1.PullRequest{Number: 1, BaseBranch: base, HeadBranch: name, FromFork: fork}
	default:
		return nil, fmt.Errorf("plan: unknown event type %q (push, pull_request or tag)", typ)
	}
	return ev, nil
}

func git(args ...string) string {
	out, err := exec.Command("git", args...).Output()
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}
