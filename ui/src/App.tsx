// The interface's pages (ARCHITECTURE.md §15): runs, the projects and
// each project's runs, the analyses and each analysis's runs, a run, a step, a file, the pipelines, a pipeline's graph of steps, its launch form,
// the image builds and one build, and the style guide, each at its own
// address, inside the sidebar.
import { Route, Routes } from "react-router";
import { AppShell } from "./components/ui/AppShell";
import { Analyses } from "./pages/Analyses";
import { Analysis } from "./pages/Analysis";
import { Build, Builds } from "./pages/Builds";
import { File } from "./pages/File";
import { Launch } from "./pages/Launch";
import { Accounts } from "./pages/Accounts";
import { Agents } from "./pages/Agents";
import { ConnectAgent } from "./pages/ConnectAgent";
import { Requests } from "./pages/Requests";
import { Pipeline } from "./pages/Pipeline";
import { Pipelines } from "./pages/Pipelines";
import { Projects } from "./pages/Projects";
import { Run } from "./pages/Run";
import { Runs } from "./pages/Runs";
import { Step } from "./pages/Step";
import { StyleGuide } from "./pages/StyleGuide";

function Placeholder({ title }: { title: string }) {
  return <h1 className="text-xl font-semibold">{title}</h1>;
}

export function App() {
  return (
    <AppShell>
        <Routes>
          <Route path="/" element={<Runs />} />
          <Route path="/projects" element={<Projects />} />
          <Route path="/projects/:key" element={<Runs />} />
          <Route path="/analyses" element={<Analyses />} />
          <Route path="/analyses/:number" element={<Analysis />} />
          <Route path="/runs/:run" element={<Run />} />
          <Route path="/runs/:run/steps/:step" element={<Step />} />
          <Route path="/runs/:run/steps/:step/:key" element={<Step />} />
          <Route path="/files/:digest" element={<File />} />
          <Route path="/accounts" element={<Accounts />} />
          <Route path="/agents" element={<Agents />} />
          <Route path="/agents/connect" element={<ConnectAgent />} />
          <Route path="/requests" element={<Requests />} />
          <Route path="/pipelines" element={<Pipelines />} />
          <Route path="/pipelines/:name" element={<Pipeline />} />
          <Route path="/pipelines/:name/:version" element={<Pipeline />} />
          <Route path="/pipelines/:name/:version/start" element={<Launch />} />
          <Route path="/builds" element={<Builds />} />
          <Route path="/builds/:build" element={<Build />} />
          <Route path="/style" element={<StyleGuide />} />
          <Route path="*" element={<Placeholder title="Not found" />} />
        </Routes>
    </AppShell>
  );
}
