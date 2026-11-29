declare module 'js-yaml' {
  export class Type<T extends object> {
    constructor(tag: string, options: { kind: 'scalar'; construct: (value: string | null) => T;
      instanceOf: new (value: string) => T; represent: (value: T) => string });
  }
  interface Schema { extend<T extends object>(type: Type<T>): Schema }
  export const DEFAULT_SCHEMA: Schema;
  export function load(text: string, options: { schema: Schema }): unknown;
  export function dump(value: unknown, options: { schema: Schema; lineWidth: number; noRefs: boolean }): string;
}
