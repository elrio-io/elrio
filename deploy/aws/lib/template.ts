// The template each release carries (ARCHITECTURE.md §14.7): the whole setup as
// one CloudFormation template, with no region, no lookups and no files of its
// own, so that `elrio cloud up` can set up elrio in any account and region
// without Node.js or CDK.
import * as cdk from "aws-cdk-lib";
import { ElrioStack } from "./elrio-stack";

export function app(): cdk.App {
  const app = new cdk.App({
    analyticsReporting: false,
    // Each resource's CDK path, as the CDK command line adds: without it
    // every resource of an install made with that command line would change.
    context: { "aws:cdk:enable-path-metadata": true },
  });
  // Every resource carries this tag: cost allocation and the strays check.
  // Not the budget, which costs nothing: the elrio-install role may not tag
  // one, so an upgrade would fail until an admin had changed the role.
  cdk.Tags.of(app).add("project", "elrio", { excludeResourceTypes: ["AWS::Budgets::Budget"] });
  // The construct's name stays "Elrio" whatever the install is called: the
  // logical IDs are made from it, and the first install was made with it.
  new ElrioStack(app, "Elrio", {
    // No assets, so no CDK bootstrap: the template is used on its own.
    synthesizer: new cdk.DefaultStackSynthesizer({ generateBootstrapVersionRule: false }),
  });
  return app;
}

/** The template, as an object. */
export function template(): Record<string, unknown> {
  const assembly = app().synth();
  return assembly.getStackByName("Elrio").template as Record<string, unknown>;
}
