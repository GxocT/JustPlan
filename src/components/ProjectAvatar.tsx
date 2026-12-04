import { chipClass } from "../palette";
import type { ProjectDto } from "../types";
import { cn } from "../utils";

type AvatarProject = Pick<ProjectDto, "label" | "colorIndex" | "iconImage">;

// The single presentation rule for a project chip: an image wins and fills the
// circle, otherwise the label sits on the palette background. Shared by the
// rail and the project settings preview so both always agree.
export function ProjectAvatar({
  project,
  className,
}: {
  project: AvatarProject;
  className?: string;
}) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "grid size-11 shrink-0 place-items-center overflow-hidden rounded-full text-sm font-semibold text-ink",
        !project.iconImage && chipClass(project.colorIndex),
        className,
      )}
    >
      {project.iconImage ? (
        <img src={project.iconImage} alt="" className="size-full object-cover" />
      ) : (
        project.label
      )}
    </span>
  );
}
