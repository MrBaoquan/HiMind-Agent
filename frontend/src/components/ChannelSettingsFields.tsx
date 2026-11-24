import { useId } from 'react';

type Field = {
  key: string;
  label: string;
  required: boolean;
  field:
    | { kind: 'text'; max_chars: number }
    | { kind: 'choice'; options: { value: string; label: string }[] }
    | { kind: 'boolean' };
};

export type ProviderSettingsView = {
  provider_id: string;
  schema_version: 1;
  display_name: string;
  setup: { kind: 'managed' } | { kind: 'form'; fields: Field[] };
};

export function ChannelSettingsFields({
  provider,
  disabled = false,
}: {
  provider: ProviderSettingsView;
  disabled?: boolean;
}) {
  const id = useId();
  if (provider.schema_version !== 1 || provider.setup.kind !== 'form') return null;

  return (
    <fieldset disabled={disabled}>
      <legend>{provider.display_name}</legend>
      {provider.setup.fields.map(({ key, label, required, field }) => {
        const inputId = `${id}-${key}`;
        return (
          <div className="setting-row" key={key}>
            <label htmlFor={inputId}>{label}</label>
            {field.kind === 'text' ? (
              <input id={inputId} name={key} type="text" maxLength={field.max_chars} required={required} />
            ) : field.kind === 'choice' ? (
              <select id={inputId} name={key} defaultValue="" required={required}>
                <option value="">请选择</option>
                {field.options.map(option => (
                  <option key={option.value} value={option.value}>{option.label}</option>
                ))}
              </select>
            ) : (
              <select id={inputId} name={key} defaultValue="" required={required}>
                <option value="">请选择</option>
                <option value="true">是</option>
                <option value="false">否</option>
              </select>
            )}
          </div>
        );
      })}
    </fieldset>
  );
}
