import { activateOnKey } from "../../utils/activateOnKey";

type ChoiceCardProps = {
  selected: boolean;
  onSelect: () => void;
  title: string;
  description: string;
};

/** Selectable card with a radio dot, used by the server and channel dialogs. */
function ChoiceCard({ selected, onSelect, title, description }: ChoiceCardProps) {
  return (
    <div
      className={`host-type-card${selected ? " selected" : ""}`}
      onClick={onSelect}
      role="button"
      tabIndex={0}
      aria-pressed={selected}
      onKeyDown={(e) => activateOnKey(e, onSelect)}
    >
      <div className="host-type-radio">
        <div className="host-type-radio-dot" />
      </div>
      <div className="host-type-info">
        <div className="host-type-name">{title}</div>
        <div className="host-type-desc">{description}</div>
      </div>
    </div>
  );
}

export default ChoiceCard;
