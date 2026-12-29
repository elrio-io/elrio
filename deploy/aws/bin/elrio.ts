#!/usr/bin/env node
// The CDK app, for `pnpm exec cdk synth` while working on the setup. The
// template a release carries is made by bin/template.ts.
import { app } from "../lib/template";

app().synth();
