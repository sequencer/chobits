import { ComboBox, Dropdown } from '@carbon/react';
import { useSliceT } from '../i18n';
import { DROPDOWN_MESSAGES } from '../i18n/common';
import '../styles/carbon-form-controls.scss';

interface FieldProps<T extends string> {
  id: string;
  label: string;
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
  size?: 'sm' | 'md' | 'lg';
}

interface DropdownFieldProps<T extends string> extends FieldProps<T> {
  options: readonly [value: T, text: string, disabled?: boolean][];
  className?: string;
  hideLabel?: boolean;
  helperText?: string;
  type?: 'inline' | 'default';
  'aria-label'?: string;
}

export function DropdownField<T extends string>({ label, value, options, onChange, ...props }: DropdownFieldProps<T>) {
  const t = useSliceT(DROPDOWN_MESSAGES);
  // Keep empty-string choices (e.g. Auto) distinct from a missing selection.
  const items = options.map(([value, text, disabled]) => ({ value, text, disabled }));
  return (
    <Dropdown
      {...props}
      autoAlign
      translateWithId={(key) => t(key)}
      titleText={label}
      label={label}
      items={items}
      itemToString={(item) => item?.text ?? ''}
      selectedItem={items.find((item) => item.value === value) ?? null}
      onChange={({ selectedItem }) => {
        if (selectedItem) onChange(selectedItem.value);
      }}
    />
  );
}

interface SuggestionFieldProps extends FieldProps<string> {
  options: [value: string, displayName: string][];
  placeholder: string;
}

export function SuggestionField({ label, value, options, onChange, ...props }: SuggestionFieldProps) {
  const t = useSliceT(DROPDOWN_MESSAGES);
  const names = new Map(options);
  const describe = (item: string) => {
    const name = names.get(item);
    return name && name !== item ? `${item} (${name})` : item;
  };

  return (
    <ComboBox
      {...props}
      allowCustomValue
      autoAlign
      translateWithId={(key) => t(key)}
      titleText={label}
      items={Array.from(names.keys())}
      selectedItem={value || null}
      downshiftProps={{
        // A highlighted suggestion must not replace a typed address or model on blur.
        stateReducer: (state, { selectItem, changes }) => selectItem
          ? { ...changes, inputValue: state.inputValue, selectedItem: state.selectedItem }
          : changes,
      }}
      itemToElement={describe}
      shouldFilterItem={({ item, inputValue }) =>
        !inputValue || names.has(inputValue) || describe(item).toLowerCase().includes(inputValue.toLowerCase())
      }
      onInputChange={onChange}
      onChange={({ selectedItem, inputValue }) => onChange(selectedItem ?? inputValue ?? '')}
    />
  );
}
