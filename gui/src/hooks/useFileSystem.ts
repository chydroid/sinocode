import { useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { FileEntry } from "../types";

export function useFileSystem() {
  const [files, setFiles] = useState<FileEntry[]>([]);
  const [currentPath, setCurrentPath] = useState<string>("");
  const [isLoading, setIsLoading] = useState(false);

  // 列出文件
  const listFiles = useCallback(async (path: string) => {
    setIsLoading(true);
    try {
      const entries = await invoke<FileEntry[]>("list_files", { path });
      setFiles(entries);
      setCurrentPath(path);
      return entries;
    } catch (err) {
      console.error("列出文件失败:", err);
      return [];
    } finally {
      setIsLoading(false);
    }
  }, []);

  // 读取文件
  const readFile = useCallback(async (path: string) => {
    try {
      const content = await invoke<string>("read_file", { path });
      return content;
    } catch (err) {
      console.error("读取文件失败:", err);
      return null;
    }
  }, []);

  // 写入文件
  const writeFile = useCallback(async (path: string, content: string) => {
    try {
      await invoke("write_file", { path, content });
      return true;
    } catch (err) {
      console.error("写入文件失败:", err);
      return false;
    }
  }, []);

  return {
    files,
    currentPath,
    isLoading,
    listFiles,
    readFile,
    writeFile,
  };
}
