// The software that made a result: the container image by a name people
// know, where there is one, and by the ID that names exactly that software.
import type { Program } from "../api/client";

export function Software({ program, whole = false }: { program: Program; /** The whole ID, and not only its start. */ whole?: boolean }) {
  if (program.type === "process") return <span data-field="software">Programs installed on the machine that ran it, without a container</span>;
  const id = program.image_digest.replace(/^sha256:/, "");
  return (
    <span data-field="software" className="wrap-anywhere">
      {program.image && <span className="font-mono">{program.image}</span>}
      {program.image && " · "}
      image{" "}
      <span className="font-mono" title={program.image_digest}>
        {whole ? id : id.slice(0, 12)}
      </span>
      {" · "}
      {program.platform}
    </span>
  );
}
