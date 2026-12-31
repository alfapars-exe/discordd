/** What the shared client code expects from its web bundler. */
declare const __APP_VERSION__: string;
interface ImportMeta {
  readonly env: {
    readonly DEV: boolean;
    readonly BASE_URL: string;
    readonly [name: `VITE_${string}`]: string | undefined;
  };
  glob<T>(pattern: string | string[], options?: object): Record<string, () => Promise<T>>;
}
declare module '*?url' {
  const url: string;
  export default url;
}
declare module '*?url&no-inline' {
  const url: string;
  export default url;
}
declare module '*?worker&url' {
  const url: string;
  export default url;
}
