// The release's template, made once for every test file. No AWS account
// is needed.
import { Template } from "aws-cdk-lib/assertions";
import { app, template } from "../lib/template";

let made: Template | undefined;

/** The template, for CDK's assertions. */
export function synth(): Template {
  made ??= Template.fromStack(app().node.findChild("Elrio") as never);
  return made;
}

export { template };

/** A resource's properties, as JSON text, CloudFormation's joins and all. */
export function text(value: unknown): string {
  return JSON.stringify(value);
}
