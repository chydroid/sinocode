declare module "react-syntax-highlighter" {
  import { ComponentType, CSSProperties } from "react";

  export interface SyntaxHighlighterProps {
    language?: string;
    style?: CSSProperties;
    customStyle?: CSSProperties;
    PreTag?: string | ComponentType<unknown>;
    children: string;
    [key: string]: unknown;
  }

  export const Prism: ComponentType<SyntaxHighlighterProps>;
  export const Light: ComponentType<SyntaxHighlighterProps>;
  export default Prism;
}

declare module "react-syntax-highlighter/dist/esm/styles/prism" {
  import { CSSProperties } from "react";
  export const oneDark: CSSProperties;
  export const oneLight: CSSProperties;
  export const vscDarkPlus: CSSProperties;
}
